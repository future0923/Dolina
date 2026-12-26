use super::*;
use crate::host::AgentStatus;
use agent_core::{Effort, ModelInfo, PermissionMode};
use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

#[path = "handoff_tests.rs"]
mod handoff_tests;

#[path = "instruction_tests.rs"]
mod instructions;

#[path = "command_tests.rs"]
mod commands;

#[gpui_kit::test]
fn settings_return_and_agent_menu_preserve_the_draft_without_implicit_selection(
    cx: &mut TestAppContext,
) {
    let cwd = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let mut host = AgentHost::fixture();
        for agent in AgentKind::BUILTIN {
            let model = ModelInfo {
                provider: agent.descriptor().id.into(),
                id: format!("{}-model", agent.descriptor().id),
                supported_efforts: vec![Effort::Low],
                default_effort: Some(Effort::Low),
                ..Default::default()
            };
            host.replace(
                agent,
                AgentRuntime {
                    binary: Some("/test/bin/agent".into()),
                    version: Some("1.0".into()),
                    status: AgentStatus::Ready,
                    models: vec![model.clone()],
                    default_model: Some(model),
                    ..Default::default()
                },
            );
        }
        cx.set_global(host);
    });
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(cwd.path().into()), Some(Vec::new())))
        })
        .unwrap()
    });
    let mut window = VisualTestContext::from_window(handle, cx);
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.input("保留这条草稿", cx);
        window.press("cmd-,", cx);
    });
    window.run_until_parked();
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("settings-page").visible());
        assert!(workspace.read(cx).settings == Some(SettingsTab::Agents));
        assert!(workspace.read(cx).settings_focus.is_focused(window));
        window.press("enter", cx);
        assert!(workspace.read(cx).settings == Some(SettingsTab::Agents));
        window.press("escape", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        let view = workspace.read(cx);
        assert!(view.settings.is_none());
        let s = view.focused_session(cx).unwrap();
        assert_eq!(s.read(cx).agent, AgentKind::Pi);
        assert_eq!(s.read(cx).mode(), PermissionMode::Ask);

        window.click("agent-picker", cx);
        window.press("enter", cx);
        assert_eq!(s.read(cx).agent, AgentKind::Pi);
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
        assert_eq!(s.read(cx).agent, AgentKind::Codex);
        assert_eq!(s.read(cx).model(cx).unwrap().id, "codex-model");
        assert_eq!(s.read(cx).mode(), PermissionMode::Ask);
        assert!(!s.read(cx).has_history());
        assert_eq!(
            workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx),
            "保留这条草稿"
        );
    });
}

#[gpui_kit::test]
fn explicit_new_chat_reuses_empty_tab_with_the_current_default(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let mut host = AgentHost::fixture();
        for agent in AgentKind::BUILTIN {
            host.replace(
                agent,
                AgentRuntime {
                    status: AgentStatus::Ready,
                    ..Default::default()
                },
            );
        }
        cx.set_global(host);
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        let draft = workspace.read(cx).focused_session(cx).unwrap();
        assert_eq!(draft.read(cx).agent, AgentKind::Pi);
        cx.global_mut::<AgentHost>()
            .set_fixture_default(AgentKind::Codex);
        // The existing draft stays Pi until the user explicitly requests a new chat.
        assert_eq!(draft.read(cx).agent, AgentKind::Pi);
        window.press("cmd-n", cx);
        assert_eq!(workspace.read(cx).focused_session(cx).unwrap(), draft);
        assert_eq!(draft.read(cx).agent, AgentKind::Codex);
    });
}

pub(super) fn fixture_window(cx: &TestAppContext, cwd: &Path) -> (VisualTestContext, Entity<Workspace>) {
    let (handle, view) = cx.update(|cx| {
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(cwd.into()), Some(Vec::new())))
        })
        .unwrap()
    });
    let context = VisualTestContext::from_window(handle, cx);
    context.run_until_parked();
    (context, view)
}

#[gpui_kit::test]
fn external_files_can_be_dropped_immediately_after_typing(cx: &mut TestAppContext) {
    use gpui_kit::{ExternalPaths, FileDropEvent, PlatformInput};

    let cwd = tempfile::tempdir().unwrap();
    let notes = cwd.path().join("notes.md");
    let archive = cwd.path().join("archive.zip");
    std::fs::write(&notes, "# Notes").unwrap();
    std::fs::write(&archive, b"fixture").unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    let position = window.update(|window, cx| {
        window.render_frame(cx);
        window.press("a", cx);
        assert!(window.last_input_was_keyboard());
        window.find("project-composer").bounds().center()
    });
    let paths = ExternalPaths([archive, cwd.path().into(), notes].into_iter().collect());
    window.update(|window, cx| {
        window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Entered {
            position,
            paths: paths.clone(),
        }), cx);
        window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Exited), cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        assert!(workspace.read(cx).focused_session(cx).unwrap().read(cx).draft_attachments.is_empty());
        window.press("b", cx);
        window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Entered { position, paths }), cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Submit { position }), cx);
    });
    window.run_until_parked();
    window.update(|_, cx| {
        let view = workspace.read(cx);
        let session = view.focused_session(cx).unwrap();
        let names = session.read(cx).draft_attachments.iter().map(|file| file.name()).collect::<Vec<_>>();
        assert_eq!(names, ["notes.md", "archive.zip"]);
        assert_eq!(view.panes[0].read(cx).draft_text_for_test(cx), "ab");
    });
}

#[gpui_kit::test]
#[ignore = "requires an isolated Codex CLI home with a configured provider"]
fn codex_native_fork_and_recovered_queue_are_independent(cx: &mut TestAppContext) {
    use agent_core::PermissionMode;
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_STEER_QA").unwrap()).canonicalize().unwrap();
    assert!(cwd.starts_with("/private/tmp") || cwd.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    for name in ["DOLINA_DATA_DIR", "CODEX_HOME"] {
        assert!(PathBuf::from(std::env::var_os(name).unwrap()).canonicalize().unwrap().starts_with(cwd.parent().unwrap()));
    }
    palette_host(cx);
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(AgentKind::Codex);
        assert_eq!(runtime.status, AgentStatus::Ready, "{:?}", runtime.error);
        cx.global_mut::<AgentHost>().replace(AgentKind::Codex, runtime);
        cx.global_mut::<AgentHost>().set_fixture_default(AgentKind::Codex);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let source = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let live = std::env::var_os("DOLINA_FORK_LIVE").is_some();
    let initial = if live {
        "Remember DOLINA_FORK_CEDAR_671 for later. Now write 60 distinct short numbered lines about counting. Do not use tools."
    } else { "First native fork fixture" };
    let cutoff = if live {
        "Second native fork fixture @layout.rs. Ignore the file reference; describe the attached image color. No tools."
    } else { "Second native fork fixture @layout.rs" };
    let screenshot = cwd.join("fork-fixture.png");
    image::RgbaImage::from_pixel(120, 80, image::Rgba([12, 138, 240, 255])).save(&screenshot).unwrap();
    let screenshot = crate::attachments::load(screenshot).unwrap();
    window.update(|_, cx| {
        source.update(cx, |state, cx| {
            assert_eq!(state.agent, AgentKind::Codex);
            state.set_approval(PermissionMode::ReadOnly, cx);
            assert!(state.submit(initial.into(), crate::session::Submission::Send, cwd.clone(), false, cx));
        });
    });
    wait_loopback(&mut window, "Codex active before queuing", |window| window.update(|_, cx| source.read(cx).can_steer()));
    let restored = window.update(|_, cx| {
        source.update(cx, |state, cx| {
            state.draft_attachments.push(screenshot);
            assert!(state.submit(cutoff.into(), crate::session::Submission::FollowUp, cwd.clone(), false, cx));
        });
        let summary = source.read(cx).summary().unwrap();
        cx.new(|cx| Session::open(&summary, AgentKind::Codex, Vec::new(), cx))
    });
    wait_loopback(&mut window, "read persisted queue without starting it", |window| window.update(|_, cx| !restored.read(cx).loading));
    window.update(|_, cx| {
        let state = restored.read(cx);
        assert!(state.restored_queue() && state.follow_ups_paused());
        assert!(state.scheduled_order().is_none() && !state.has_process());
        let (text, files) = crate::attachments::split(state.follow_ups().next().unwrap().1);
        assert_eq!(text, cutoff);
        assert_eq!(files[0].name(), "fork-fixture.png");
    });
    wait_loopback(&mut window, "source has finished both turns", |window| window.update(|_, cx| {
        let state = source.read(cx);
        state.status() == Status::Idle && state.items.iter().any(|item| matches!(&item.kind, ItemKind::User { text } if crate::attachments::split(text).0 == cutoff))
    }));
    let original = window.update(|window, cx| {
        let state = source.read(cx);
        let row = state.items.iter().find(|item| matches!(&item.kind, ItemKind::User { text } if crate::attachments::split(text).0 == cutoff)).unwrap().id;
        assert!(state.has_forkable_row(row));
        let original = state.fork_source().unwrap();
        assert!(agent_codex::is_managed(&original));
        workspace.update(cx, |workspace, cx| workspace.fork_at(source.clone(), row, window, cx));
        original
    });
    wait_loopback(&mut window, "Codex native branch at a selected turn", |window| window.update(|_, cx| {
        let focused = workspace.read(cx).focused_session(cx).unwrap();
        focused != source && focused.read(cx).fork_origin().is_some() && !focused.read(cx).loading
    }));
    let branch = window.update(|_, cx| {
        let branch = workspace.read(cx).focused_session(cx).unwrap();
        let state = branch.read(cx);
        assert_ne!(state.fork_source(), Some(original.clone()));
        assert!(agent_codex::is_managed(&state.fork_source().unwrap()));
        assert!(state.items.iter().any(|item| matches!(&item.kind, ItemKind::User { text } if text == initial)));
        assert!(!state.items.iter().any(|item| matches!(&item.kind, ItemKind::User { text } if crate::attachments::split(text).0 == cutoff)));
        let pane = workspace.read(cx).panes[workspace.read(cx).focused].clone();
        assert_eq!(pane.read(cx).draft_text_for_test(cx), cutoff);
        assert_eq!(state.draft_attachments[0].name(), "fork-fixture.png");
        assert_eq!(state.mode(), PermissionMode::ReadOnly);
        branch
    });
    window.update(|_, cx| branch.update(cx, |state, cx| {
        let prompt = if live {
            "Only the new fork continues. Reply with the code word from the first message, then a space, then the color of the attached image (one lowercase word). Do not use tools."
        } else {
            state.draft_attachments.clear();
            "Only the new fork continues"
        };
        assert!(state.submit(prompt.into(), crate::session::Submission::Send, cwd.clone(), false, cx));
    }));
    wait_loopback(&mut window, "fork continues with its own native thread", |window| window.update(|_, cx| {
        let state = branch.read(cx);
        state.status() == Status::Idle && state.items.iter().any(|item| match &item.kind {
            ItemKind::Assistant { text, streaming: false } if live => text.contains("DOLINA_FORK_CEDAR_671") && text.to_lowercase().contains("blue"),
            ItemKind::User { text } if !live => text == "Only the new fork continues",
            _ => false,
        })
    }));
    window.update(|_, cx| {
        assert_eq!(source.read(cx).fork_source(), Some(original));
        assert!(!source.read(cx).items.iter().any(|item| matches!(&item.kind, ItemKind::User { text } if text.starts_with("Only the new fork continues"))));
    });
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        window.press("cmd-k", cx);
        window.input("Only the new fork continues", cx);
        assert!(window.find(("palette-result", 0usize)).visible());
        assert!(!workspace.read(cx).palette.as_ref().unwrap().has_selection());
        window.press("down", cx);
        window.press("enter", cx);
        assert!(branch.read(cx).search_hit.is_some());
    });
    window.executor().advance_clock(Duration::from_millis(250));
    window.run_until_parked();
    window.update(|window, cx| {
        let (id, title) = { let state = branch.read(cx); (state.conversation_id().unwrap(), state.title().to_string()) };
        workspace.update(cx, |workspace, cx| workspace.rename_conversation(id, title, window, cx));
        window.render_frame(cx);
        window.press("cmd-a", cx);
        window.input("Fork renamed", cx);
        window.click("save-conversation-name", cx);
        assert_eq!(branch.read(cx).title().as_ref(), "Fork renamed");
    });
    let branch_id = window.update(|_, cx| branch.read(cx).conversation_id().unwrap());
    window.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.archive_conversation(branch.clone(), window, cx));
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
        assert!(branch.read(cx).archived());
    });
    window.executor().advance_clock(Duration::from_millis(250));
    window.run_until_parked();
    window.update(|window, cx| {
        let record = store::conversation_store().load(branch_id).unwrap();
        assert!(record.archived_at().is_some());
        assert_eq!(record.display_title(), "Fork renamed");
        window.render_frame(cx);
        window.press("cmd-k", cx);
        window.input("Fork renamed", cx);
        assert!(window.try_find(("palette-result", 0usize)).is_none());
    });
}

#[gpui_kit::test]
fn sidebar_filter_requires_selection_and_tab_navigates_its_rows(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("sidebar-filter", cx);
    });
    window.executor().advance_clock(Duration::from_millis(180));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("session-filter-menu").visible());
        window.press("enter", cx);
        assert!(window.find("session-filter-menu").visible());
        assert!(!workspace.read(cx).session_filter.active());
        window.press("tab", cx);
        window.press("tab", cx);
        window.press("enter", cx);
        let stored = SessionSummary::legacy(cwd.path().into(), "存档对话".into(), SystemTime::UNIX_EPOCH,
            agent_core::NativeResume::File { path: cwd.path().join("old.jsonl") });
        assert!(!workspace.read(cx).session_filter.accepts_saved(&stored));
        assert!(window.try_find("session-filter-menu").is_none());
        window.press("enter", cx);
    });
    window.executor().advance_clock(Duration::from_millis(180));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("session-filter-menu").visible());
        window.press("escape", cx);
        assert!(window.try_find("session-filter-menu").is_none());
    });
}

#[gpui_kit::test]
fn automation_form_saves_paused_and_history_does_not_activate_on_enter(cx: &mut TestAppContext) {
    let project = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, _) = fixture_window(cx, project.path());
    window.simulate_resize(gpui_kit::size(px(580.), px(680.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("rail-automation", cx);
    });
    window.executor().advance_clock(Duration::from_millis(240));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("automation-page").visible());
        window.click("auto-new", cx);
    });
    window.executor().advance_clock(Duration::from_millis(240));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("automation-editor").visible());
        window.press("enter", cx);
        window.input("Daily check", cx);
        window.click("automation-clock-entry", cx);
        window.render_frame(cx);
        assert!(window.find("automation-time-picker").visible());
        window.press("enter", cx);
        assert!(window.find("automation-time-picker").visible());
        window.press("down", cx);
        window.press("enter", cx);
        window.press("down", cx);
        window.press("enter", cx);
        window.click("automation-prompt", cx);
        window.input("Read marker.txt", cx);
        window.render_frame(cx);
        window.press("tab", cx);
        window.press("tab", cx);
        window.press("enter", cx);
    });
    window.executor().advance_clock(Duration::from_millis(240));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("automation-editor").is_none());
        window.click(("auto-history", 1u64), cx);
    });
    window.executor().advance_clock(Duration::from_millis(240));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("automation-history").visible());
        window.press("enter", cx);
        assert!(window.find("automation-history").visible());
        window.press("escape", cx);
    });
}

pub(super) fn wait_loopback(window: &mut VisualTestContext, name: &str, ready: impl FnMut(&mut VisualTestContext) -> bool) {
    wait_for(window, name, Duration::from_secs(90), ready)
}

/// Real model turns that edit and test code can take minutes.
pub(super) fn wait_model(window: &mut VisualTestContext, name: &str, ready: impl FnMut(&mut VisualTestContext) -> bool) {
    wait_for(window, name, Duration::from_secs(420), ready)
}

fn wait_for(window: &mut VisualTestContext, name: &str, limit: Duration, mut ready: impl FnMut(&mut VisualTestContext) -> bool) {
    let until = Instant::now() + limit;
    loop {
        window.executor().advance_clock(Duration::from_millis(25));
        window.run_until_parked();
        if ready(window) { return; }
        assert!(Instant::now() < until, "fixture did not reach {name}");
        std::thread::sleep(Duration::from_millis(12));
    }
}

pub(crate) fn loopback_runtime(agent: AgentKind) -> AgentRuntime {
    // These isolated loopback providers have no native subscription.
    // Verify the actual CLI catalog before using the fixture in the UI.
    let adapter = agent.adapter();
    let binary = adapter.locate().expect("missing fixture CLI");
    let catalog = adapter.catalog(&binary).unwrap();
    let expected = if agent == AgentKind::Pi { "mock" } else { "dolina-mock" };
    assert_eq!(catalog.default_model.as_ref().map(|m| m.id.as_str()), Some(expected));
    AgentRuntime {
        binary: Some(binary),
        status: AgentStatus::Ready,
        models: catalog.models,
        default_model: catalog.default_model,
        ..Default::default()
    }
}

#[gpui_kit::test]
#[ignore = "requires isolated Pi and Codex CLI homes with local mock model providers"]
fn native_handoff_delivers_previous_turns_after_reopening(cx: &mut TestAppContext) {
    use agent_core::{Record, StageLog};
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_HANDOFF_QA").unwrap()).canonicalize().unwrap();
    assert!(cwd.starts_with(std::env::temp_dir().canonicalize().unwrap()) || cwd.starts_with("/private/tmp"));
    for key in ["DOLINA_DATA_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
        assert!(PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap().starts_with(cwd.parent().unwrap()));
    }
    let index = store::conversation_store();
    assert!(index.list().unwrap().conversations.is_empty());
    palette_host(cx);
    cx.update(|cx| for agent in [AgentKind::Pi, AgentKind::Codex] {
        let runtime = loopback_runtime(agent);
        cx.global_mut::<AgentHost>().replace(agent, runtime);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let first = "请分析这个项目的测试。 [qa:reply]";
    let second = "再说一个可靠性问题。 [qa:reply]";
    let note = "你认可他说的吗？";
    let submit = |window: &mut VisualTestContext, session: &Entity<Session>, text: &str| {
        window.update(|_, cx| session.update(cx, |s, cx| {
            assert!(s.submit(text.into(), crate::session::Submission::Send, cwd.clone(), false, cx));
        }));
    };
    let settled = |window: &mut VisualTestContext, session: &Entity<Session>, count: usize| {
        wait_loopback(window, "completed replies", |window| window.update(|_, cx| {
            let s = session.read(cx);
            s.status() == Status::Idle && s.items.iter()
                .filter(|item| matches!(&item.kind, ItemKind::Assistant { text, streaming: false } if !text.is_empty()))
                .count() >= count
        }));
    };
    submit(&mut window, &session, first);
    settled(&mut window, &session, 1);
    submit(&mut window, &session, second);
    settled(&mut window, &session, 2);
    let (summary, prior_reply) = window.update(|_, cx| session.update(cx, |s, cx| {
        let reply = s.items.iter().rev().find_map(|item| match &item.kind {
            ItemKind::Assistant { text, .. } => Some(text.clone()),
            _ => None,
        }).unwrap();
        s.request_handoff(AgentKind::Codex, note.into(), cx).unwrap();
        (s.summary().unwrap(), reply)
    }));
    let id = summary.id().unwrap();
    let archive = std::fs::read_to_string(index.handoff_file(id, 1)).unwrap();
    assert!(archive.contains(first) && archive.contains(second) && archive.contains(&prior_reply));
    assert_eq!(index.load(id).unwrap().handoffs[0].note, note);

    let resumed = window.update(|_, cx| {
        cx.new(|cx| Session::open(&summary, AgentKind::Codex, Vec::new(), cx))
    });
    wait_loopback(&mut window, "restored handoff", |window| window.update(|_, cx| !resumed.read(cx).loading));
    submit(&mut window, &resumed, note);
    settled(&mut window, &resumed, 3);
    // Simulate a crash between receiving the reply and recording acceptance.
    // Restoring the native thread should repair the receipt without replaying.
    let mut pending = index.load(id).unwrap();
    let delivery = pending.handoffs[0].delivery.as_mut().unwrap();
    assert!(delivery.accepted);
    delivery.accepted = false;
    index.update(&pending).unwrap();
    let resumed = window.update(|_, cx| {
        resumed.update(cx, |s, cx| s.release_if_idle(cx));
        let summary = index.load(id).unwrap();
        let mut saved = resumed.read(cx).summary().unwrap();
        saved.record = Some(summary);
        cx.new(|cx| Session::open(&saved, AgentKind::Codex, Vec::new(), cx))
    });
    wait_loopback(&mut window, "reconcile receipt", |window| window.update(|_, cx| {
        !resumed.read(cx).loading && !resumed.read(cx).reading_state
    }));
    assert!(index.load(id).unwrap().handoffs[0].delivery.as_ref().unwrap().accepted);
    submit(&mut window, &resumed, "只说优先级。");
    settled(&mut window, &resumed, 4);
    let sent = StageLog::read_stages(&index.phase(id, 1)).into_iter().flatten().filter_map(|record| match record {
        Record::Out { frame, .. } if frame["method"] == "turn/start" => frame["params"]["input"][0]["text"].as_str().map(str::to_owned),
        _ => None,
    }).collect::<Vec<_>>();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].starts_with(note) && sent[0].ends_with(note));
    assert!(sent[0].contains(first) && sent[0].contains(second) && sent[0].contains(&prior_reply));
    assert_eq!(sent[1], "只说优先级。");
    window.update(|_, cx| resumed.update(cx, |s, cx| {
        assert!(s.items.iter().any(|item| matches!(&item.kind, ItemKind::User { text } if text == note)));
        // A partial replay must never silently replace a damaged frozen prefix.
        std::fs::write(index.handoff_file(id, 1), "damaged").unwrap();
        let error = s.request_handoff(AgentKind::Pi, "继续".into(), cx).unwrap_err();
        assert!(error.contains("无法校验上一阶段"));
        assert_eq!(s.agent, AgentKind::Codex);
        assert_eq!(index.load(id).unwrap().handoffs.len(), 1);
        assert!(!index.handoff_file(id, 2).exists());
        std::fs::write(index.handoff_file(id, 1), &archive).unwrap();
        s.request_handoff(AgentKind::Pi, "继续".into(), cx).unwrap();
    }));
    let archive = std::fs::read_to_string(index.handoff_file(id, 2)).unwrap();
    assert!(archive.contains(first) && archive.contains(second) && archive.contains("只说优先级。"));
    assert_eq!(archive.matches(first).count(), 1, "do not carry previous hidden payloads recursively");
    let returned = index.load(id).unwrap();
    assert_eq!(returned.handoffs[1].resumed_from, Some(1));
    assert!(returned.resume.as_ref().unwrap().same_session(returned.handoffs[0].resume.as_ref().unwrap()));
    // Restart before the first returning prompt. The original Pi history should
    // appear once in the timeline and never consume the new handoff receipt.
    let pi = window.update(|_, cx| {
        let saved = resumed.read(cx).summary().unwrap();
        cx.new(|cx| Session::open(&saved, AgentKind::Pi, Vec::new(), cx))
    });
    wait_loopback(&mut window, "restored returning Pi", |window| window.update(|_, cx| {
        !pi.read(cx).loading && !pi.read(cx).reading_state
    }));
    submit(&mut window, &pi, "核对增量。 [qa:reply]");
    settled(&mut window, &pi, 5);
    let payloads = StageLog::read_stages(&index.phase(id, 2)).into_iter().flatten().filter_map(|record| match record {
        Record::Out { frame, .. } if frame["type"] == "prompt" => frame["message"].as_str().map(str::to_owned),
        _ => None,
    }).collect::<Vec<_>>();
    assert_eq!(payloads.len(), 1);
    assert!(payloads[0].contains("只说优先级。") && !payloads[0].contains(first) && !payloads[0].contains(second));
    assert!(index.load(id).unwrap().handoffs[1].delivery.as_ref().unwrap().accepted);
    // Exercise the real dialog on the restored conversation. Confirming alone
    // must not start Gemini or send the note to a provider.
    window.simulate_resize(gpui_kit::size(px(1060.), px(820.)));
    window.update(|window, cx| {
        assert_eq!(pi.read(cx).items.iter().filter(|i| matches!(&i.kind, ItemKind::User { text } if text == first)).count(), 1);
        cx.global_mut::<AgentHost>().replace(AgentKind::Gemini, AgentRuntime {
            status: AgentStatus::Ready, binary: Some(cwd.join("never-launch")), ..Default::default()
        });
        crate::handoff::open(pi.clone(), window, cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        let gemini = ("handoff-agent", AgentKind::Gemini.index());
        window.click(gemini, cx);
        window.render_frame(cx);
        assert_eq!(window.find(gemini).selected(), Some(true));
        assert_ne!(window.find("confirm-handoff").disabled(), Some(true));
        window.click("confirm-handoff", cx);
        assert!(!window.has_active_dialog(cx));
        assert_eq!(pi.read(cx).agent, AgentKind::Gemini);
    });
    let saved = index.load(id).unwrap();
    assert_eq!(saved.agent, "gemini");
    assert!(saved.resume.is_none() && saved.handoffs[2].delivery.is_none());
    assert!(StageLog::read_stages(&index.phase(id, 3)).is_empty());
}

#[gpui_kit::test]
#[ignore = "requires isolated Pi and Codex CLI homes with configured model providers"]
fn native_pi_and_codex_steer_queue_and_handoff(cx: &mut TestAppContext) {
    use agent_core::{ItemKind, Record, StageLog};
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_STEER_QA").unwrap()).canonicalize().unwrap();
    assert!(cwd.starts_with(std::env::temp_dir().canonicalize().unwrap()) || cwd.starts_with("/private/tmp"));
    for key in ["DOLINA_DATA_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
        assert!(PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap().starts_with(cwd.parent().unwrap()));
    }
    let index = store::conversation_store();
    assert!(index.list().unwrap().conversations.is_empty());
    palette_host(cx);
    cx.update(|cx| for agent in [AgentKind::Pi, AgentKind::Codex] {
        let runtime = AgentRuntime::probe(agent);
        assert_eq!(runtime.status, AgentStatus::Ready, "{}: {:?}", agent.setup().name, runtime.error);
        cx.global_mut::<AgentHost>().replace(agent, runtime);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let live_model = std::env::var_os("DOLINA_STEER_LIVE").is_some();
    let reference = cwd.join("layout.rs");
    let attachment = cwd.join("layout-notes.md");
    std::fs::write(&reference, "pub struct Layout;").unwrap();
    std::fs::write(&attachment, "Fixture layout notes").unwrap();
    for (phase, agent) in [AgentKind::Pi, AgentKind::Codex].into_iter().enumerate() {
        let initial = if live_model {
            format!("DOLINA_FIRST_{phase}. This is a UI streaming test. Please write 140 numbered, distinct short sentences about counting: one sentence per line, no introduction or shortcuts. Do not use tools or access files.")
        } else { format!("[qa:slow] DOLINA_FIRST_{phase}. Reply without using tools.") };
        let steer = format!("[qa:reply] @layout.rs DOLINA_STEER_{phase}. Reply with only STEER_OK; do not use any tools.");
        let first = format!("[qa:reply] DOLINA_QUEUE_FIRST_{phase}. Reply with only FIRST_OK. Do not use any tools.");
        let drop = format!("[qa:reply] DOLINA_QUEUE_REMOVE_{phase}. Do not use any tools.");
        let last = format!("[qa:reply] DOLINA_QUEUE_LAST_{phase}. Reply with only LAST_OK. Do not use any tools.");
        window.update(|window, cx| {
            session.update(cx, |s, cx| s.set_approval(PermissionMode::ReadOnly, cx));
            assert_eq!(session.read(cx).agent, agent);
            window.input(&initial, cx);
            window.press("enter", cx);
        });
        wait_loopback(&mut window, "a live, steerable turn", |window| window.update(|_, cx| {
            let s = session.read(cx);
            s.can_steer() && s.items.iter().any(|item| matches!(item.kind, ItemKind::Assistant { streaming: true, .. }))
        }));
        let messages = if agent == AgentKind::Pi { vec![&first, &drop, &last, &steer] } else { vec![&first, &drop, &last] };
        for (position, message) in messages.iter().enumerate() {
            window.update(|window, cx| {
                let pane = {
                    let w = workspace.read(cx);
                    w.panes[w.focused].clone()
                };
                pane.update(cx, |p, cx| p.focus_input(window, cx));
                window.render_frame(cx);
                window.input(message, cx);
                if *message == &steer {
                    session.update(cx, |session, cx| {
                        session.draft_attachments.push(crate::attachments::load(attachment.clone()).unwrap());
                        cx.notify();
                    });
                }
            });
            window.run_until_parked();
            window.update(|window, cx| {
                window.render_frame(cx);
                if position == 0 { window.click("send", cx); } else { window.press("enter", cx); }
            });
            wait_loopback(&mut window, "one more pending follow-up", |window| window.update(|_, cx| {
                session.read(cx).follow_ups().count() == position + 1
            }));
        }
        let ids = window.update(|window, cx| {
            let queued = session.read(cx).follow_ups().collect::<Vec<_>>();
            assert_eq!(queued.iter().map(|(_, text)| crate::attachments::split(text).0).collect::<Vec<_>>(),
                messages.iter().map(|text| text.as_str()).collect::<Vec<_>>());
            let ids = queued.iter().map(|(id, _)| *id).collect::<Vec<_>>();
            window.render_frame(cx);
            window.click(("cancel-follow-up", ids[1]), cx);
            let workspace = workspace.read(cx);
            let pane = workspace.panes[workspace.focused].clone();
            pane.update(cx, |pane, cx| pane.focus_input(window, cx));
            window.render_frame(cx);
            window.input(if agent == AgentKind::Pi { "保留我的草稿" } else { &steer }, cx);
            if agent == AgentKind::Codex {
                session.update(cx, |session, cx| {
                    session.draft_attachments.push(crate::attachments::load(attachment.clone()).unwrap());
                    cx.notify();
                });
            }
            ids
        });
        window.run_until_parked();
        window.update(|window, cx| {
            window.render_frame(cx);
            if agent == AgentKind::Pi {
                assert!(window.find("queue-tray").visible());
                assert!(window.find(("queue-steer", ids[3])).visible());
                assert!(window.find(("message-file-reference", 0usize)).visible());
                assert!(window.find(("queued-attachment", 0usize)).visible());
                let session_id = session.read(cx).conversation_id().unwrap();
                let saved = crate::queue_journal::load(&crate::host::data_dir(), session_id).unwrap();
                assert_eq!(saved.len(), 3);
                assert!(saved.iter().all(|entry| !entry.uncertain));
                assert!(saved.last().unwrap().text.contains("@layout.rs"));
                window.click(("queue-steer", ids[3]), cx);
                let workspace = workspace.read(cx);
                assert_eq!(workspace.panes[workspace.focused].read(cx).draft_text_for_test(cx), "保留我的草稿");
            } else {
                window.press("cmd-enter", cx);
            }
            assert_eq!(session.read(cx).follow_ups().count(), 2);
        });
        wait_loopback(&mut window, "both uncancelled messages and turn completion", |window| window.update(|_, cx| {
            let s = session.read(cx);
            s.status() == Status::Idle && s.items.iter().any(|item| matches!(&item.kind, ItemKind::User { text } if text == &last))
        }));
        let stable = window.update(|_, cx| {
            let s = session.read(cx);
            assert!(!s.items.iter().any(|item| matches!(&item.kind, ItemKind::User { text } if text == &drop)));
            let shown = s.items.iter().find(|item| matches!(&item.kind, ItemKind::User { text } if text == &steer)).unwrap();
            assert_eq!(shown.attachments[0].name(), "layout-notes.md");
            s.summary().and_then(|summary| summary.id()).unwrap()
        });
        let outgoing = StageLog::read_stages(&index.phase(stable, phase)).into_iter().flatten()
            .filter_map(|record| match record { Record::Out { frame, .. } => Some(frame), _ => None }).collect::<Vec<_>>();
        let find = |marker: &str| outgoing.iter().position(|frame| frame.to_string().contains(marker)).unwrap_or_else(|| panic!("no outgoing {marker}"));
        let first_at = find(&first);
        let last_at = find(&last);
        let steer_at = find(&steer);
        assert!(steer_at < first_at && first_at < last_at);
        assert!(outgoing.iter().all(|frame| !frame.to_string().contains(&drop)));
        if agent == AgentKind::Codex {
            assert_eq!(outgoing[steer_at]["method"], "turn/steer");
            assert_eq!(outgoing[first_at]["method"], "turn/start");
            assert_eq!(outgoing[last_at]["method"], "turn/start");
            assert_eq!(find(&initial), outgoing.iter().position(|frame| frame["method"] == "turn/start").unwrap());
            window.update(|window, cx| {
                let state = workspace.read(cx).focused_session(cx).unwrap();
                let state = state.read(cx);
                let row = state.items.iter().find(|item| matches!(&item.kind, ItemKind::User { text } if text == &first)).unwrap().id;
                assert!(!state.has_forkable_row(row), "a handed-off conversation cannot be forked at a native turn");
                let _ = window;
            });
        } else {
            assert_eq!(outgoing[steer_at]["streamingBehavior"], "steer");
            assert!(outgoing[first_at]["streamingBehavior"].is_null());
            assert!(outgoing[last_at]["streamingBehavior"].is_null());
        }

        if std::env::var_os("DOLINA_STEER_CHECK_COMPACTION").is_some() {
            let measured_count = |session: &Session| session.items.iter().filter(|item| matches!(&item.kind,
                ItemKind::Notice { text, .. } if text.starts_with("已压缩上下文 "))).count();
            let before = window.update(|_, cx| measured_count(session.read(cx)));
            window.update(|_, cx| session.update(cx, |s, cx| s.compact(String::new(), cx)));
            wait_loopback(&mut window, "a confirmed context compaction", |window| window.update(|_, cx| {
                let s = session.read(cx);
                assert!(!s.items.iter().any(|item| matches!(&item.kind,
                    ItemKind::Notice { level: agent_core::Level::Error, text } if text.contains("compact") || text.contains("压缩"))),
                    "{agent:?} compaction failed: {:?}", s.items.iter().filter_map(|item| match &item.kind {
                        ItemKind::Notice { level: agent_core::Level::Error, text } => Some(text.as_str()), _ => None,
                    }).collect::<Vec<_>>());
                s.status() == Status::Idle && measured_count(s) > before
            }));
            window.update(|_, cx| assert_eq!(measured_count(session.read(cx)), before + 1));
        }

        let target = if agent == AgentKind::Pi { AgentKind::Codex } else { AgentKind::Pi };
        window.update(|window, cx| {
            let pane = {
                let workspace = workspace.read(cx);
                workspace.panes[workspace.focused].clone()
            };
            pane.update(cx, |pane, cx| pane.focus_input(window, cx));
            window.render_frame(cx);
            window.press("cmd-a", cx);
            window.input("保留交接前的草稿", cx);
            let path = index.handoff_file(stable, phase + 1);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "existing-fixture-do-not-overwrite").unwrap();
            assert!(session.update(cx, |s, cx| s.request_handoff(target, "目标：不能覆盖".into(), cx)).is_err());
            assert_eq!(index.load(stable).unwrap().agent, agent.descriptor().id);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "existing-fixture-do-not-overwrite");
            std::fs::remove_file(path).unwrap();
            session.update(cx, |s, cx| s.request_handoff(target, format!("目标：DOLINA_HANDOFF_{phase}"), cx)).unwrap();
            let record = index.load(stable).unwrap();
            assert_eq!(record.id, stable);
            assert_eq!(record.agent, target.descriptor().id);
            assert_eq!(record.handoffs.len(), phase + 1);
            let w = workspace.read(cx);
            assert_eq!(w.panes[w.focused].read(cx).draft_text_for_test(cx), "保留交接前的草稿");
            window.press("cmd-a", cx);
            window.press("backspace", cx);
        });
    }
}

#[gpui_kit::test]
fn shift_enter_keeps_the_composer_multiline_without_submitting(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, dir.path());
    window.update(|window, cx| {
        window.render_frame(cx);
        window.input("第一行", cx);
        window.press("shift-enter", cx);
        window.input("第二行", cx);
    });
    window.run_until_parked();
    window.update(|_, cx| {
        let w = workspace.read(cx);
        assert_eq!(w.panes[0].read(cx).draft_text_for_test(cx), "第一行\n第二行");
        assert!(w.focused_session(cx).unwrap().read(cx).items.is_empty());
    });
}

#[cfg(unix)]
fn slow_codex(dir: &std::path::Path, on_thread_start: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("codex");
    std::fs::write(&script, format!(r#"#!/bin/sh
while IFS= read -r line; do
  req=$(printf '%s\n' "$line" | sed -n 's/^{{"id":\([^,]*\),"method":"\([^"]*\)".*/\1 \2/p')
  [ -z "$req" ] && continue
  id=${{req%% *}}
  case "${{req#* }}" in
    thread/start) {on_thread_start}
      printf '{{"id":%s,"result":{{"thread":{{"id":"0193b5a2-7c1e-7a51-9c3f-1d2e3f4a5b6c","path":"/tmp/dolina-fixture.jsonl"}},"model":"fixture"}}}}\n' "$id" ;;
    config/read) printf '{{"id":%s,"result":{{"config":{{}}}}}}\n' "$id" ;;
    *) printf '{{"id":%s,"result":{{}}}}\n' "$id" ;;
  esac
done
"#)).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
fn send_to_slow_codex(cx: &mut TestAppContext, on_thread_start: &str)
    -> (tempfile::TempDir, VisualTestContext, Entity<Session>, Entity<Workspace>) {
    let cwd = tempfile::tempdir().unwrap();
    let binary = slow_codex(cwd.path(), on_thread_start);
    palette_host(cx);
    cx.executor().allow_parking();
    cx.update(|cx| cx.global_mut::<AgentHost>().replace(AgentKind::Codex, AgentRuntime {
        status: AgentStatus::Ready, binary: Some(binary), ..Default::default()
    }));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let session = window.update(|window, cx| {
        window.render_frame(cx);
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |state, cx| state.pick_agent(AgentKind::Codex, cx)).unwrap();
        assert!(session.update(cx, |state, cx| state.submit("启动较慢时发出的消息".into(),
            crate::session::Submission::Send, cwd.path().into(), false, cx)));
        let state = session.read(cx);
        assert!(state.launch_row(), "the message shows while the agent starts");
        let (text, _, since, label) = state.launch_preview().unwrap();
        assert_eq!(text, "启动较慢时发出的消息");
        assert!(since.is_some());
        assert_eq!(label, "正在启动 Codex");
        assert!(!state.items.iter().any(|item| matches!(item.kind, ItemKind::User { .. })));
        session
    });
    (cwd, window, session, workspace)
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_message_shows_at_once_while_its_agent_starts(cx: &mut TestAppContext) {
    let (_cwd, mut window, session, _workspace) = send_to_slow_codex(cx, "sleep 1;");
    let since = window.update(|_, cx| session.read(cx).launch_preview().unwrap().2);
    wait_for(&mut window, "Codex accepting the message", Duration::from_secs(20), |window| window.update(|window, cx| {
        window.render_frame(cx);
        let state = session.read(cx);
        let Some(user) = state.items.iter().find(|item| matches!(item.kind, ItemKind::User { .. })) else {
            assert!(state.launch_row(), "the message stays while Codex creates its thread");
            return false;
        };
        assert_eq!(user.born, since, "the shown message turns into the agent's row without entering again");
        assert!(!state.launch_row());
        true
    }));
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_message_whose_agent_fails_to_start_returns_to_the_composer(cx: &mut TestAppContext) {
    let (_cwd, mut window, session, workspace) = send_to_slow_codex(cx, "exit 3;");
    wait_for(&mut window, "the failed launch ending", Duration::from_secs(20),
        |window| window.update(|_, cx| !session.read(cx).launch_row()));
    window.update(|_, cx| {
        let state = session.read(cx);
        assert!(state.launch_preview().is_none());
        assert!(!state.items.iter().any(|item| matches!(item.kind, ItemKind::User { .. })));
        let w = workspace.read(cx);
        assert_eq!(w.panes[w.focused].read(cx).draft_text_for_test(cx), "启动较慢时发出的消息");
    });
}

#[gpui_kit::test]
fn approvals_keep_the_global_slot_and_a_failed_queued_launch_retains_its_message(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        host.set_fixture_concurrency(1, 1);
        for agent in [AgentKind::Pi, AgentKind::Codex] {
            host.replace(agent, AgentRuntime {
                status: AgentStatus::Ready, binary: Some(cwd.path().join("nonexistent-agent")),
                ..Default::default()
            });
        }
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let (waiting, queued) = window.update(|window, cx| {
        let waiting = workspace.read(cx).focused_session(cx).unwrap();
        waiting.update(cx, |state, cx| state.apply_records_for_test(&[
            Record::In { at: 1, frame: json!({"type":"extension_ui_request","id":"wait-slot",
                "method":"select","title":"等待人工处理","options":["继续"]}) },
        ], false, cx));
        assert_eq!(waiting.read(cx).status(), Status::NeedsApproval);
        assert!(!workspace.read(cx).slot_available(AgentKind::Codex, cx));
        cx.global_mut::<AgentHost>().set_fixture_concurrency(2, 1);
        assert!(!workspace.read(cx).slot_available(AgentKind::Pi, cx));
        assert!(workspace.read(cx).slot_available(AgentKind::Codex, cx));
        cx.global_mut::<AgentHost>().set_fixture_concurrency(1, 1);
        workspace.update(cx, |w, cx| w.new_chat(Some(cwd.path().into()), window, cx));
        let queued = workspace.read(cx).focused_session(cx).unwrap();
        assert_ne!(queued, waiting);
        queued.update(cx, |state, cx| state.pick_agent(AgentKind::Codex, cx)).unwrap();
        let should_queue = workspace.read(cx).should_schedule(&queued, cx);
        assert!(should_queue);
        assert!(queued.update(cx, |state, cx| state.submit("等待时输入的草稿".into(), crate::session::Submission::Send,
            cwd.path().into(), should_queue, cx)));
        workspace.update(cx, |w, cx| w.drain_schedule(cx));
        assert_eq!(queued.read(cx).scheduled_text(), Some("等待时输入的草稿"));
        (waiting, queued)
    });
    window.update(|_, cx| {
        waiting.update(cx, |state, cx| state.apply_records_for_test(&[Record::Exit { at: 2, code: Some(0), stderr: String::new() }], false, cx));
        workspace.update(cx, |w, cx| w.drain_schedule(cx));
    });
    window.run_until_parked();
    window.update(|_, cx| {
        let state = queued.read(cx);
        assert!(state.scheduled_text().is_none());
        let w = workspace.read(cx);
        let draft = w.panes[w.focused].read(cx).draft_text_for_test(cx);
        if crate::queue_journal::enabled() {
            assert!(draft.is_empty(), "don't duplicate the queued text in the composer");
            assert!(state.restored_queue());
            assert_eq!(state.follow_ups().map(|(_, text)| text).collect::<Vec<_>>(), ["等待时输入的草稿"]);
            let journal = crate::queue_journal::load(&crate::host::data_dir(), state.conversation_id().unwrap()).unwrap();
            assert_eq!(journal.len(), 1);
            assert_eq!(journal[0].text, "等待时输入的草稿");
        } else {
            assert_eq!(draft, "等待时输入的草稿");
        }
    });
}

#[gpui_kit::test]
fn conversation_leases_follow_the_shared_slots(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        host.set_fixture_concurrency(1, 1);
        host.replace(AgentKind::Pi, AgentRuntime {
            status: AgentStatus::Ready, binary: Some(cwd.path().join("nonexistent-agent")),
            ..Default::default()
        });
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let first = window.update(|window, cx| {
        let first = workspace.read(cx).focused_session(cx).unwrap();
        first.update(cx, |state, cx| state.apply_records_for_test(&[
            Record::In { at: 1, frame: json!({"type":"extension_ui_request","id":"wait-slot",
                "method":"select","title":"等待人工处理","options":["继续"]}) },
        ], false, cx));
        assert_eq!(first.read(cx).status(), Status::NeedsApproval);
        workspace.update(cx, |w, cx| {
            w.chat_sync(cx);
            let key = first.entity_id().to_string();
            assert!(w.crew.runs.holds_chat(&key), "a waiting conversation holds its slot");
        });
        workspace.update(cx, |w, cx| w.new_chat(Some(cwd.path().into()), window, cx));
        first
    });
    window.run_until_parked();
    window.update(|_, cx| {
        let second = workspace.read(cx).focused_session(cx).unwrap();
        assert_ne!(second, first);
        assert!(!workspace.read(cx).chat_slot(&second, cx), "the only slot is taken");
        // Resending an edit checks scheduling inside the active Session update.
        assert!(second.update(cx, |s, cx| Workspace::should_queue_edit(s, cx)));
        first.update(cx, |state, cx| state.apply_records_for_test(&[
            Record::Exit { at: 2, code: Some(0), stderr: String::new() },
        ], false, cx));
        workspace.update(cx, |w, cx| {
            w.chat_sync(cx);
            let key = first.entity_id().to_string();
            assert!(!w.crew.runs.holds_chat(&key), "an idle conversation lets go");
        });
        assert!(workspace.read(cx).chat_slot(&second, cx), "the next conversation may start");
        assert!(!second.update(cx, |s, cx| Workspace::should_queue_edit(s, cx)));
    });
}

pub(super) fn palette_host(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        cx.set_global(AgentHost::fixture());
    });
}

#[gpui_kit::test]
fn overview_failure_jumps_to_original_and_does_not_retry(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    let failed = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |state, cx| {
            state.apply_records_for_test(&[agent_core::Record::Out {
                at: 1,
                frame: serde_json::json!({"type":"prompt","message":"崩溃验收"}),
            }], false, cx);
            assert!(state.is_running());
            state.apply_process_output_for_test(agent_core::Output::Exit(Some(1)), cx);
            assert_eq!(state.failure().unwrap().1, "Agent 意外退出");
            assert_eq!(state.items.iter().filter(|row| matches!(row.kind, ItemKind::Notice { level: agent_core::Level::Error, .. })).count(), 1);
        });
        workspace.update(cx, |workspace, cx| workspace.show_overview(window, cx));
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("overview-open-failure", cx);
        assert_eq!(workspace.read(cx).focused_session(cx).unwrap(), failed);
        assert!(failed.read(cx).search_hit.is_some());
        window.render_frame(cx);
        window.click("handle-agent-failure", cx);
        assert!(failed.read(cx).failure().is_none());
        assert!(!failed.read(cx).has_process());
        workspace.update(cx, |workspace, cx| workspace.show_settings(SettingsTab::Shortcuts, window, cx));
        window.render_frame(cx);
        assert!(window.find("shortcuts-page").visible());
    });
}

#[gpui_kit::test]
fn sidebar_shell_command_preview_only_exists_while_the_request_is_pending(cx: &mut TestAppContext) {
    use agent_core::{Answer, ApprovalChoice, ConversationMeta, Record, ToolStatus};
    use serde_json::json;
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let mut record = ConversationMeta::new("侧栏测试".into(), cwd.path().into(), cwd.path().into(),
        AgentKind::Pi.descriptor().id.into(), agent_core::now_ms());
    record.awaiting_first_prompt = true;
    let summary = SessionSummary::from_record(record);
    window.update(|window, cx| workspace.update(cx, |w, cx| w.open_stored(&summary, window, cx)));
    window.run_until_parked();
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let preview = ("sidebar-activity", session.entity_id().as_u64());
    let incoming = |frame| Record::In { at: agent_core::now_ms(), frame };
    let update = |window: &mut VisualTestContext, records: &[Record]| {
        window.update(|window, cx| {
            session.update(cx, |state, cx| state.apply_records_for_test(records, false, cx));
            window.render_frame(cx);
        });
    };
    let command = |id: &str, script: &str| incoming(json!({
        "type":"tool_execution_start", "toolCallId":id, "toolName":"bash", "args":{"command":script},
    }));
    let ask = |id: &str| incoming(json!({
        "type":"extension_ui_request", "id":format!("request-{id}"), "method":"select",
        "title":format!("dolina-approval:{id}"), "options":["allow","allow-session","deny"],
    }));
    let answer = |id: &str, choice| Record::Answer { at: agent_core::now_ms(), request_id: format!("request-{id}"),
        answer: Answer::Approval { choice, edited: None, reason: String::new() } };

    update(&mut window, &[
        Record::Out { at: agent_core::now_ms(), frame: json!({"type":"prompt","message":"侧栏测试"}) },
        incoming(json!({"type":"agent_start"})),
        incoming(json!({"type":"message_start","message":{"role":"user","content":"侧栏测试"}})),
        command("first", "echo first"),
    ]);
    window.update(|window, cx| {
        let state = session.read(cx);
        assert_eq!(state.status(), Status::Running);
        assert_eq!(state.activity().as_deref(), Some("$ echo first"));
        assert!(window.try_find(preview).is_none());
    });
    update(&mut window, &[ask("first")]);
    window.update(|window, cx| {
        assert_eq!(session.read(cx).sidebar_activity().unwrap().0, "$ echo first");
        assert!(window.find(preview).visible());
    });
    update(&mut window, &[answer("first", ApprovalChoice::AllowForSession)]);
    window.update(|window, cx| {
        let state = session.read(cx);
        assert_eq!(state.status(), Status::Running);
        assert!(state.items.iter().any(|item| matches!(&item.kind, ItemKind::Tool(tool)
            if tool.status == ToolStatus::Running && tool.input["command"] == "echo first")));
        assert!(window.try_find(preview).is_none());
    });
    update(&mut window, &[command("automatic", "echo automatic")]);
    window.update(|window, _| assert!(window.try_find(preview).is_none()));
    update(&mut window, &[command("next", "echo next"), ask("next")]);
    window.update(|window, cx| {
        assert_eq!(session.read(cx).sidebar_activity().unwrap().0, "$ echo next");
        assert!(window.find(preview).visible());
    });
    update(&mut window, &[answer("next", ApprovalChoice::Deny)]);
    window.update(|window, _| assert!(window.try_find(preview).is_none()));
    update(&mut window, &[incoming(json!({
        "type":"tool_execution_start", "toolCallId":"read", "toolName":"read", "args":{"path":"README.md"},
    }))]);
    window.update(|window, cx| {
        assert_eq!(session.read(cx).activity().as_deref(), Some("读取 README.md"));
        assert!(session.read(cx).sidebar_activity().is_none());
        assert!(window.try_find(preview).is_none(), "a running tool keeps the row on one line");
    });
}

#[gpui_kit::test]
fn handoff_does_not_grant_codex_automatic_commands_from_pi_prompt_mode(cx: &mut TestAppContext) {
    use agent_core::PermissionMode;
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|_, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |state, cx| {
            assert_eq!(state.agent, AgentKind::Pi);
            state.set_approval(PermissionMode::AcceptEdits, cx);
            assert_eq!(state.handoff_mode(AgentKind::Codex), Some(PermissionMode::Ask));
        });
    });
}

#[gpui_kit::test]
fn handoff_success_shows_a_centered_content_width_toast_and_expires(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));

    let wide = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        workspace.update(cx, |workspace, cx| {
            workspace.on_session_event(&session, &SessionEvent::HandedOff { target: AgentKind::Codex, stage: 2 }, window, cx);
        });
        window.render_frame(cx);
        let toast = window.find("handoff-toast");
        let rect = toast.bounds();
        assert_ne!(toast.role(), Some(gpui_kit::Role::Button));
        assert!(window.try_find("session-toast").is_none());
        assert!((f32::from(rect.center().x) - 720.).abs() <= 1.);
        assert_eq!(rect.top(), px(62.));
        assert!(rect.size.width < px(260.));
        rect.size.width
    });

    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        let rect = window.find("handoff-toast").bounds();
        assert_eq!(rect.size.width, wide);
        assert!((f32::from(rect.center().x) - 450.).abs() <= 1.);
    });
    window.run_until_parked();
    window.executor().advance_clock(Duration::from_millis(2_500));
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("handoff-toast").visible());
    });
    window.executor().advance_clock(Duration::from_millis(100));
    window.run_until_parked();
    window.executor().advance_clock(Duration::from_millis(250));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("handoff-toast").is_none());
        workspace.update(cx, |workspace, cx| workspace.notify_handoff(AgentKind::Pi, 2, window, cx));
        window.render_frame(cx);
        assert!(window.find("handoff-toast").bounds().size.width < wide);
    });
}

#[gpui_kit::test]
fn handoff_dialog_tab_leaves_note_and_enter_activates_the_focused_button(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        crate::handoff::open(session, window, cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        assert_ne!(window.find("cancel-handoff").focused(), Some(true));
        assert_ne!(window.find("confirm-handoff").focused(), Some(true));
        // The note starts focused; Tab moves on instead of indenting it.
        window.press("tab", cx);
        window.render_frame(cx);
        assert_eq!(window.find("cancel-handoff").focused(), Some(true));
        // Enter reaches the button the user tabbed to, not the dialog's own Confirm.
        window.press("enter", cx);
        assert!(!window.has_active_dialog(cx));
    });
}

#[gpui_kit::test]
fn handoff_dialog_offers_gemini_without_widening_permissions(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        host.set_fixture_default(AgentKind::Pi);
        for agent in AgentKind::BUILTIN {
            host.replace(agent, AgentRuntime {
                status: AgentStatus::Ready, binary: Some(cwd.path().join("fixture-agent")),
                ..Default::default()
            });
        }
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let gemini = AgentKind::Gemini;
    let row = ("handoff-agent", gemini.index());
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        assert_eq!(session.read(cx).handoff_mode(gemini), Some(PermissionMode::Ask));
        crate::handoff::open(session.clone(), window, cx);
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find(row).label(), Some("Gemini CLI"));
        assert_ne!(window.find(row).selected(), Some(true));
        assert_ne!(window.find("confirm-handoff").focused(), Some(true));
        window.click(row, cx);
        window.render_frame(cx);
        assert_eq!(window.find(row).selected(), Some(true));
        assert_ne!(window.find("confirm-handoff").focused(), Some(true));
        window.click("cancel-handoff", cx);
        assert_eq!(session.read(cx).agent, AgentKind::Pi);
        assert!(!window.has_active_dialog(cx));
        session.update(cx, |s, cx| s.set_approval(PermissionMode::ReadOnly, cx));
        assert_eq!(session.read(cx).handoff_mode(gemini), None);
        crate::handoff::open(session.clone(), window, cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click(row, cx);
        window.render_frame(cx);
        assert_eq!(window.find(row).selected(), Some(true));
        assert_eq!(window.find("confirm-handoff").disabled(), Some(true));
        window.click("cancel-handoff", cx);
        assert_eq!(session.read(cx).mode(), PermissionMode::ReadOnly);
    });
    use PermissionMode::*;
    for agent in AgentKind::BUILTIN {
        if agent == gemini { continue; }
        for (source, expected) in [(Ask, Some(Ask)), (ReadOnly, None), (Plan, None), (AcceptEdits, Some(AcceptEdits)),
            (Auto, Some(AcceptEdits)), (Bypass, Some(Bypass))] {
            assert_eq!(gemini.descriptor().inherited_mode(agent.descriptor(), source), expected);
        }
    }
}

#[gpui_kit::test]
fn handoff_dialog_scrolls_only_the_body_in_a_short_window(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;

    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        let host = cx.global_mut::<AgentHost>();
        for agent in AgentKind::BUILTIN {
            host.replace(agent, AgentRuntime {
                status: AgentStatus::Ready,
                binary: Some(cwd.path().join("fixture-agent")),
                ..Default::default()
            });
        }
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |state, cx| state.apply_records_for_test(&[
            Record::In { at: 1, frame: json!({"type":"tool_execution_start","toolCallId":"cmd","toolName":"bash",
                "args":{"command":"echo isolated approval"}}) },
            Record::In { at: 2, frame: json!({"type":"extension_ui_request","id":"ask","method":"select",
                "title":"dolina-approval:cmd","options":["allow","allow-session","deny"]}) },
        ], false, cx));
        assert!(matches!(session.read(cx).pending(), Some(Pending::Approval { .. })));
        crate::handoff::open(session, window, cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        let title = window.find("handoff-title").bounds();
        let warning = window.find("handoff-warning").bounds();
        let body = window.find("handoff-body").bounds();
        let cancel = window.find("cancel-handoff").bounds();
        let confirm = window.find("confirm-handoff").bounds();
        assert!(body.top() <= warning.top() && warning.bottom() <= body.bottom());
        assert!(title.bottom() <= body.top() && body.bottom() <= cancel.top());
        assert!(cancel.bottom() <= px(544.) && confirm.bottom() <= px(544.));
        assert!(window.find("confirm-handoff").visible());
        for _ in 0..4 {
            window.scroll("handoff-body", gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-150.))), cx);
            window.render_frame(cx);
        }
        assert!(window.find("handoff-warning").bounds().top() < warning.top());
        assert_eq!(window.find("handoff-title").bounds(), title);
        assert_eq!(window.find("cancel-handoff").bounds(), cancel);
        assert_eq!(window.find("confirm-handoff").bounds(), confirm);
        window.click("cancel-handoff", cx);
        assert!(!window.has_active_dialog(cx));
        assert!(workspace.read(cx).focused_session(cx).unwrap().read(cx).pending().is_some());
    });
}

#[gpui_kit::test]
#[ignore = "requires a fresh isolated DOLINA_DATA_DIR and real Node.js 20+, no model"]
fn handoff_to_a_plugin_target_sends_only_the_note_and_keeps_the_conversation(cx: &mut TestAppContext) {
    use agent_core::Record;
    use crate::extensions::{Library, catalog, root};
    use serde_json::json;

    let data = root().canonicalize().unwrap();
    assert!(data.starts_with(std::env::temp_dir().canonicalize().unwrap()) || data.starts_with("/private/tmp"));
    assert!(Library::load(&data).unwrap().plugins.is_empty());
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/team-workflow");
    let mut draft = catalog::plugin_source(example.to_str().unwrap()).unwrap();
    catalog::prepare_worker_review(&data, &mut draft).unwrap();
    catalog::install_reviewed_worker(&data, draft, catalog::WorkerConsent {
        checked: [dolina_plugin_api::Capability::Storage, dolina_plugin_api::Capability::ChangesRead,
            dolina_plugin_api::Capability::AutomationRead].into(), ..Default::default() }).unwrap();

    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |state, cx| state.apply_records_for_test(&[
            Record::In { at: 1, frame: json!({"type":"tool_execution_start","toolCallId":"cmd","toolName":"bash",
                "args":{"command":"echo kept approval"}}) },
            Record::In { at: 2, frame: json!({"type":"extension_ui_request","id":"ask","method":"select",
                "title":"dolina-approval:cmd","options":["allow","allow-session","deny"]}) },
        ], false, cx));
        crate::handoff::open(session, window, cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("handoff-warning").visible());
        let row = window.find(("handoff-external", 0usize));
        assert_eq!(row.label(), Some("记进交接清单"));
        assert_ne!(row.selected(), Some(true));
        window.click(("handoff-external", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(window.find(("handoff-external", 0usize)).selected(), Some(true));
        assert!(window.try_find("handoff-warning").is_none());
        assert_ne!(window.find("confirm-handoff").focused(), Some(true));
        window.click("confirm-handoff", cx);
    });
    for _ in 0..200 {
        window.run_until_parked();
        if window.update(|window, cx| !window.has_active_dialog(cx)) { break; }
        std::thread::sleep(Duration::from_millis(50));
    }
    window.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
        let session = workspace.read(cx).focused_session(cx).unwrap();
        assert!(matches!(session.read(cx).pending(), Some(Pending::Approval { .. })));
    });
    crate::plugins::set_enabled(&data, crate::plugins::worker::points::HANDOFF, false).unwrap();
    window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        workspace.update(cx, |workspace, cx| workspace.open_handoff(session, window, cx));
        assert!(!window.has_active_dialog(cx));
        window.render_frame(cx);
        assert!(window.try_find("dock-handoff").is_none());
    });
    crate::plugins::set_enabled(&data, crate::plugins::worker::points::HANDOFF, true).unwrap();
    let plugin = Library::load(&data).unwrap().plugins.remove(0);
    let storage = plugin.worker.clone().unwrap().storage.unwrap();
    let stored = std::fs::read_to_string(data.join("worker-data").join(storage).join(&plugin.id).join("storage.json")).unwrap_or_default();
    assert!(stored.contains("目标："), "{stored}");
}

#[gpui_kit::test]
fn palette_searches_history_from_both_buttons_and_requires_selection(cx: &mut TestAppContext) {
    use agent_core::{ConversationMeta, NativeResume};

    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let mut project = Project::new(cwd.path().into());
    project.config.name = Some("Archive Collection".into());
    project.config.hidden = true;
    let mut record = ConversationMeta::new("Old Alpha".into(), project.cwd.clone(), project.cwd.clone(), "opencode".into(), 1);
    record.resume = Some(NativeResume::Provider { id: "ses_palette_test".into(), path: None });
    let id = record.id;
    project.sessions.push(SessionSummary::from_record(record));
    for index in 2..10 {
        project.sessions.push(SessionSummary::from_record(ConversationMeta::new(
            format!("Newer conversation {index}"), project.cwd.clone(), project.cwd.clone(), "opencode".into(), index,
        )));
    }
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(cwd.path().into()), Some(vec![project])))
        }).unwrap()
    });
    let mut window = VisualTestContext::from_window(handle, cx);
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("rail-search", cx);
        assert!(window.find("command-palette").visible());
        window.press("enter", cx);
        assert!(!workspace.read(cx).focused_session(cx).unwrap().read(cx).has_history());
        window.input("ARCHIVE COLLECTION", cx);
        assert!(window.try_find(("palette-result", 5_usize)).is_some());
        assert!(window.try_find(("palette-result", 6_usize)).is_none());
        window.input(" not present", cx);
        assert!(window.find("palette-empty").visible());
        window.press("escape", cx);
        assert!(!workspace.read(cx).palette.as_ref().is_some_and(crate::workspace::palette::Palette::is_open));
    });
    window.executor().advance_clock(Duration::from_millis(200));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("sidebar-search", cx);
        window.input("oLd aLpHa", cx);
        assert!(window.try_find(("palette-result", 0_usize)).is_some());
        window.press("enter", cx);
        assert!(!workspace.read(cx).focused_session(cx).unwrap().read(cx).has_history());
        window.press("down", cx);
        assert!(workspace.read(cx).palette.as_ref().unwrap().has_selection());
        window.press("enter", cx);
        assert_eq!(workspace.read(cx).focused_session(cx).unwrap().read(cx).summary().unwrap().id(), Some(id));
        window.press("cmd-k", cx);
        window.input("Old Alpha", cx);
        assert!(window.try_find(("palette-result", 0_usize)).is_some());
        assert!(window.try_find(("palette-result", 1_usize)).is_none(), "the live tab replaces its indexed copy");
        window.click_at("palette-overlay", point(px(16.), px(36.)), cx);
        assert!(!workspace.read(cx).palette.as_ref().is_some_and(crate::workspace::palette::Palette::is_open));
    });
}

#[gpui_kit::test]
fn palette_commands_reuse_workspace_actions_and_do_not_touch_the_draft(cx: &mut TestAppContext) {
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        window.render_frame(cx);
        window.input("keep this draft", cx);
        window.press("cmd-k", cx);
        window.input("关闭标签", cx);
        window.press("enter", cx);
        window.press("cmd-w", cx);
        window.press("escape", cx);
        let first = workspace.read(cx).panes[0].clone();
        assert_eq!(first.read(cx).draft_text_for_test(cx), "keep this draft");

        let execute = |window: &mut Window, label: &str, cx: &mut App| {
            window.render_frame(cx);
            window.press("cmd-k", cx);
            window.input(label, cx);
            window.press("tab", cx);
            assert!(workspace.read(cx).palette.as_ref().unwrap().has_selection());
            window.press("enter", cx);
        };
        execute(window, "新对话", cx);
        assert_eq!(first.read(cx).tabs.len(), 2);
        execute(window, "向右拆分", cx);
        assert_eq!(workspace.read(cx).panes.len(), 2);
        execute(window, "打开终端", cx);
        assert!(workspace.read(cx).review_open);
        assert!(workspace.read(cx).review_tab == ReviewTab::Terminal);
        execute(window, "切换审查面板", cx);
        assert!(!workspace.read(cx).review_open);
        let sidebar = (workspace.read(cx).sidebar_open, workspace.read(cx).sidebar_peek);
        execute(window, "切换侧栏", cx);
        assert_ne!((workspace.read(cx).sidebar_open, workspace.read(cx).sidebar_peek), sidebar);
        execute(window, "关闭标签", cx);
        assert_eq!(workspace.read(cx).panes.len(), 1);
        assert_eq!(first.read(cx).draft_text_for_test(cx), "keep this draft");
    });
}

#[gpui_kit::test]
fn slash_menu_appends_without_replacing_the_draft(cx: &mut TestAppContext) {
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        window.render_frame(cx);
        window.input("look at @src/settings.rs", cx);
        window.click("attach", cx);
        // The first entry is "委派给智能体…" in a direct conversation.
        window.press("down", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        let first = workspace.read(cx).panes[0].clone();
        assert_eq!(first.read(cx).draft_text_for_test(cx), "look at @src/settings.rs/");
        window.input("status", cx);
        assert_eq!(first.read(cx).draft_text_for_test(cx), "look at @src/settings.rs/status");
    });
}

#[gpui_kit::test]
fn session_more_splits_only_after_a_menu_choice(cx: &mut TestAppContext) {
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("session-more", cx);
    });
    window.run_until_parked();
    window.executor().advance_clock(Duration::from_millis(170));
    window.update(|window, cx| {
        window.render_frame(cx);
        let button = window.find("session-more").bounds();
        let menu = window.find(("session-menu", 1usize)).bounds();
        let gap = menu.top() - button.bottom();
        assert!((px(5.5)..=px(6.5)).contains(&gap), "menu gap was {gap:?}");
        assert_eq!(menu.size.width, px(180.));
        assert_eq!(window.find(("session-menu-item", 0usize)).bounds().size.height, px(24.));
        window.press("enter", cx);
        assert_eq!(workspace.read(cx).panes.len(), 1);
        assert!(workspace.read(cx).session_menu.is_some());
        window.press("down", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|_, cx| {
        assert_eq!(workspace.read(cx).panes.len(), 2);
        assert!(workspace.read(cx).session_menu.is_none());
    });
}

#[gpui_kit::test]
fn right_clicking_a_tab_outlines_it_until_the_menu_closes(cx: &mut TestAppContext) {
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    let tab = window.update(|window, cx| {
        window.render_frame(cx);
        let session = workspace.read(cx).panes[0].read(cx).active_session().unwrap().entity_id().as_u64();
        let tab = ElementId::from(("ptab", session));
        window.right_click(tab.clone(), cx);
        tab
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(session_menu::is_outlined(&tab, cx));
        assert!(window.try_find(("session-menu-item", 0usize)).is_some());
        window.press("enter", cx);
        assert_eq!(workspace.read(cx).panes.len(), 1);
        window.press("escape", cx);
        assert!(workspace.read(cx).session_menu.is_none());
        assert!(!session_menu::is_outlined(&tab, cx));
    });
}

#[gpui_kit::test]
fn closing_other_tabs_in_one_split_keeps_the_other_split_intact(cx: &mut TestAppContext) {
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("session-more", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.press("down", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        let (left, right) = {
            let w = workspace.read(cx);
            assert_eq!(w.panes.len(), 2);
            (w.panes[0].clone(), w.panes[1].clone())
        };
        let first_tab_on_right = right.read(cx).active_session().unwrap().clone();
        let left_draft = cx.new(|cx| Session::new(cwd.path().into(), cx));
        let right_draft = cx.new(|cx| Session::new(cwd.path().into(), cx));
        left.update(cx, |pane, cx| pane.insert_tab(1, left_draft.clone(), window, cx));
        right.update(cx, |pane, cx| pane.insert_tab(1, right_draft.clone(), window, cx));
        let previous = left.read(cx).tabs.clone();
        workspace.update(cx, |w, cx| w.close_other_tabs(right.entity_id(), &first_tab_on_right, window, cx));
        assert_eq!(left.read(cx).tabs, previous);
        assert_eq!(right.read(cx).tabs, [first_tab_on_right]);
        assert_eq!(workspace.read(cx).panes.len(), 2);
    });
}

#[gpui_kit::test]
fn memory_filter_survives_tool_replay_and_fold(cx: &mut TestAppContext) {
    use agent_core::Record;
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let (session, row) = window.update(|w,cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let name = "mcp__dolina_memory__memory_search";
        session.update(cx, |s,cx| s.apply_records_for_test(&[
            Record::In { at: 1, frame: serde_json::json!({"type":"tool_execution_start","toolCallId":"recall",
                "toolName":name,"args":{"tags":["lesson"],"scope":"project"}}) },
            Record::In { at: 2, frame: serde_json::json!({"type":"tool_execution_end","toolCallId":"recall",
                "toolName":name,"isError":false,"result":{"content":[{"type":"text","text":"Nothing is remembered here yet. (looked in: project /tmp/demo)"}]}}) },
        ], false, cx));
        let item = session.read(cx).items.iter().find(|item| matches!(item.kind, ItemKind::Tool(_))).unwrap();
        let ItemKind::Tool(tool) = &item.kind else { unreachable!() };
        assert_eq!(crate::timeline::mcp_title(tool).unwrap().1, "按标签查看项目记忆");
        let row = item.id;
        w.render_frame(cx);
        w.click(("step",row),cx);
        (session,row)
    });
    window.run_until_parked();
    window.simulate_resize(gpui_kit::size(px(900.), px(630.)));
    window.update(|w,cx| {
        let s=session.read(cx);
        assert!(s.items[s.index_of(row).unwrap()].expanded);
        w.render_frame(cx);
        assert!(w.find(("step",row)).visible());
        w.click(("step",row),cx);
    });
    window.run_until_parked();
    window.update(|_,cx| {
        let s=session.read(cx);
        assert!(!s.items[s.index_of(row).unwrap()].expanded);
    });
}

#[gpui_kit::test]
fn tool_folds_can_be_opened_and_closed_without_replacing_the_row(cx: &mut TestAppContext) {
    use agent_core::Record;
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let (session, row) = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |s, cx| s.apply_records_for_test(&[
            Record::In { at: 1, frame: serde_json::json!({"type":"tool_execution_start","toolCallId":"fold",
                "toolName":"bash","args":{"command":"shown only, not executed"}}) },
            Record::In { at: 2, frame: serde_json::json!({"type":"tool_execution_end","toolCallId":"fold",
                "toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"first numbered line\nlast numbered line"}]}}) },
        ], false, cx));
        let row = session.read(cx).items.iter().find(|item| matches!(item.kind, ItemKind::Tool(_))).unwrap().id;
        window.render_frame(cx);
        window.click(("step", row), cx);
        (session, row)
    });
    window.run_until_parked();
    window.update(|window, cx| {
        let s = session.read(cx);
        assert!(s.items[s.index_of(row).unwrap()].expanded);
        window.render_frame(cx);
        window.click(("step", row), cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        let s = session.read(cx);
        assert!(!s.items[s.index_of(row).unwrap()].expanded);
        window.render_frame(cx);
        assert!(window.find(("step", row)).visible());
    });
}

#[gpui_kit::test]
fn large_diff_keeps_its_omission_notice_and_does_not_change_the_worktree(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cwd = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(cwd.path()).status().unwrap().success());
    let file = cwd.path().join("big.txt");
    let original = "line of the isolated diff\n".repeat(2003);
    std::fs::write(&file, &original).unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    let review = window.update(|_, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_review(false, cx));
        workspace.read(cx).review.clone()
    });
    wait_loopback(&mut window, "the large local Git diff", |window| window.update(|_, cx| {
        review.read(cx).changes().files.iter().any(|file| file.path == "big.txt")
    }));
    window.update(|window, cx| {
        review.update(cx, |review, cx| review.jump_to("big.txt", cx));
        window.render_frame(cx);
        assert!(window.try_find(("review-truncated", 0_usize)).is_some());
    });
    assert_eq!(std::fs::read_to_string(file).unwrap(), original);
}

#[gpui_kit::test]
fn open_code_queue_can_remove_a_middle_message_and_command_log_keeps_scroll_intent(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::{Value, json};

    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let mut records: Vec<Record> = include_str!("../../../agent_acp/fixtures/opencode-session.jsonl").lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .take_while(|record| !matches!(record, Record::Out { frame, .. } if frame["method"] == "session/prompt"))
        .collect();
    records.push(Record::Out { at: 1000, frame: json!({"id":999,"method":"session/prompt","params":{"prompt":[{"type":"text","text":"检查日志"}]}}) });
    records.extend(["first", "middle", "last"].into_iter().map(|text|
        Record::Queue { at: 1050, text: text.into(), references: Vec::new(), images: Vec::new() }));
    let update = |at, update: Value| Record::In { at, frame: json!({"method":"session/update","params":{"sessionId":"ses_0001","update":update}}) };
    records.push(update(1100, json!({
        "sessionUpdate":"tool_call", "toolCallId":"terminal-test", "kind":"execute", "title":"fixture log",
        "status":"in_progress", "rawInput":{"command":"fixture log"}
    })));
    let output = |count| update(1200 + count as u64, json!({
        "sessionUpdate":"tool_call_update", "toolCallId":"terminal-test", "status":"in_progress",
        "content":[{"type":"content","content":{"type":"text","text":(0..count).map(|number| format!("line {number}")).collect::<Vec<_>>().join("\n")}}]
    }));
    records.push(output(100));
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |session, cx| session.apply_records_for_test(&records, false, cx));
        window.render_frame(cx);
        window.click(("cancel-queued", 2_u64), cx);
        assert_eq!(session.read(cx).state().queue.follow_up, ["first", "last"]);
        workspace.update(cx, |workspace, cx| workspace.open_review(true, cx));
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("terminal").visible());
        let scroll = workspace.read(cx).terminal_scroll.clone();
        assert!(scroll.max_offset().y > px(200.));
        assert!((scroll.max_offset().y + scroll.offset().y).abs() <= px(2.));
        session.update(cx, |session, cx| session.apply_records_for_test(&[output(160)], false, cx));
        window.render_frame(cx);
        assert!((scroll.max_offset().y + scroll.offset().y).abs() <= px(2.));

        scroll.set_offset(point(px(0.), px(-40.)));
        session.update(cx, |session, cx| session.apply_records_for_test(&[output(190)], false, cx));
        window.render_frame(cx);
        assert_eq!(scroll.offset().y, px(-40.));
        workspace.update(cx, |workspace, cx| workspace.new_chat(None, window, cx));
        window.render_frame(cx);
        assert!(window.try_find("terminal").is_none(), "a new conversation has no command log");
    });
}

pub(super) fn open_code_host(cx: &mut TestAppContext, status: AgentStatus) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let mut host = AgentHost::fixture();
        host.set_fixture_default(AgentKind::OpenCode);
        host.replace(AgentKind::OpenCode, AgentRuntime {
            status,
            binary: Some("/test/opencode".into()),
            version: Some(if status == AgentStatus::Outdated { "1.14.0" } else { "2.4.4" }.into()),
            commands: vec![agent_core::AgentCommand { name: "review".into(), description: "Review changes".into(), hint: Some("[path]".into()) }],
            ..Default::default()
        });
        cx.set_global(host);
    });
}

#[gpui_kit::test]
fn open_code_without_native_login_keeps_the_draft_and_offers_a_model(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::NeedsLogin);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        window.render_frame(cx);
        window.input("草稿不会发送", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        let view = workspace.read(cx);
        assert!(!view.focused_session(cx).unwrap().read(cx).gate);
        assert!(!view.focused_session(cx).unwrap().read(cx).has_history());
        assert_eq!(view.panes[0].read(cx).draft_text_for_test(cx), "草稿不会发送");
        assert!(window.find("model-groups").visible());
        window.press("escape",cx);
        let runtime = cx.global_mut::<AgentHost>();
        runtime.replace(AgentKind::OpenCode, AgentRuntime {
            status: AgentStatus::Outdated, binary: Some("/test/opencode".into()), version: Some("1.14.0".into()), ..Default::default()
        });
        window.press("cmd-,", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find(("installed-agent",AgentKind::OpenCode.index())).visible());
        assert!(!cx.global::<AgentHost>().usable(AgentKind::OpenCode));
        assert!(workspace.read(cx).settings_focus.is_focused(window));
    });
}

#[gpui_kit::test]
fn open_code_slash_selection_fills_but_does_not_send(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        window.render_frame(cx);
        window.input("/re", cx);
    });
    window.run_until_parked();
    window.executor().advance_clock(Duration::from_millis(200));
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("slash-command-menu").visible());
        window.press("enter", cx);
        assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), "/re");
        let bounds = window.find("slash-command-menu").bounds();
        window.press("down", cx);
        assert_eq!(window.find("slash-command-menu").bounds(), bounds);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), "/review ");
        assert!(!workspace.read(cx).focused_session(cx).unwrap().read(cx).has_history());
        window.render_frame(cx);
        assert!(window.try_find("slash-command-menu").is_none());
        assert!(window.find("composer-command-chip").visible());
        assert!(window.try_find("model-groups").is_none());
        window.input("main", cx);
        assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), "/review main");
        for _ in 0..5 { window.press("backspace", cx); }
        assert!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx).is_empty());
    });
}

#[gpui_kit::test]
#[ignore = "requires a fresh isolated DOLINA_DATA_DIR, no model"]
fn imported_claude_slash_command_uses_the_existing_composer(cx: &mut TestAppContext) {
    use crate::extensions::{Library, catalog, root};
    let data = root().canonicalize().unwrap();
    assert!(data.starts_with(std::env::temp_dir().canonicalize().unwrap()) || data.starts_with("/private/tmp"));
    assert!(Library::load(&data).unwrap().plugins.is_empty());
    let package = tempfile::tempdir().unwrap();
    std::fs::create_dir(package.path().join(".claude-plugin")).unwrap();
    std::fs::create_dir(package.path().join("commands")).unwrap();
    std::fs::write(package.path().join(".claude-plugin/plugin.json"), r#"{"name":"team-review"}"#).unwrap();
    std::fs::write(package.path().join("commands/review.md"), "Review changes in $ARGUMENTS.").unwrap();
    catalog::install_plugin(&data, catalog::read_plugin(package.path()).unwrap()).unwrap();

    let project = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut visual, workspace) = fixture_window(cx, project.path());
    visual.update(|window, cx| {
        window.render_frame(cx);
        window.input("/team-review:re", cx);
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(200));
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("slash-command-menu").visible());
        let pane = workspace.read(cx).panes[0].clone();
        window.press("enter", cx);
        assert_eq!(pane.read(cx).draft_text_for_test(cx), "/team-review:re");
        window.press("down", cx);
        window.press("enter", cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        let pane = workspace.read(cx).panes[0].clone();
        assert_eq!(pane.read(cx).draft_text_for_test(cx), "/team-review:review ");
        window.render_frame(cx);
        assert!(window.find("composer-command-chip").visible());
        window.input("main", cx);
        let draft = pane.read(cx).draft_text_for_test(cx);
        assert_eq!(draft, "/team-review:review main");
        let session = pane.read(cx).active_session().unwrap().read(cx);
        assert!(!session.has_history());
        assert_eq!(crate::slash::expand_managed(&draft, session.project(), session, cx).unwrap(), "Review changes in main.");

        let plugin = Library::load(&data).unwrap().plugins.remove(0);
        catalog::uninstall_plugin(&data, &plugin).unwrap();
        window.press("enter", cx);
        assert_eq!(pane.read(cx).draft_text_for_test(cx), "/team-review:review main");
        assert!(!pane.read(cx).active_session().unwrap().read(cx).has_history());
    });
}

#[gpui_kit::test]
#[ignore = "requires an isolated DOLINA_DATA_DIR, no model"]
fn claude_send_check_cancel_and_block_keep_the_original_draft(cx: &mut TestAppContext) {
    use crate::extensions::{Library, catalog, claude_plugin, root};
    cx.executor().allow_parking();
    let data = root().canonicalize().unwrap();
    assert!(data.starts_with("/private/tmp") || data.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    let source = tempfile::tempdir().unwrap();
    std::fs::create_dir(source.path().join(".claude-plugin")).unwrap();
    std::fs::create_dir(source.path().join("hooks")).unwrap();
    std::fs::write(source.path().join(".claude-plugin/plugin.json"), r#"{"name":"claude-hook-qa"}"#).unwrap();
    let publish = |command: &str| {
        std::fs::write(source.path().join("hooks/hooks.json"), serde_json::json!({"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":command}]}]}}).to_string()).unwrap();
        catalog::install_plugin(&data, catalog::read_plugin(source.path()).unwrap()).unwrap();
        let plugin = Library::load(&data).unwrap().plugins.into_iter().find(|plugin| plugin.id == "claude-hook-qa").unwrap();
        claude_plugin::set_hooks(&data, &plugin, true).unwrap();
    };
    publish("sleep 20");
    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        // Without a selected model the composer only opens the picker and
        // never reaches the pre-send hook under test.
        let model = ModelInfo { provider:"fixture".into(), id:"fixture".into(), ..Default::default() };
        cx.global_mut::<AgentHost>().replace(AgentKind::OpenCode, AgentRuntime {
            status: AgentStatus::Ready, binary: Some("/test/opencode".into()),
            version: Some("2.4.4".into()), models: vec![model.clone()], default_model: Some(model),
            ..Default::default()
        });
    });
    let (mut visual, workspace) = fixture_window(cx, cwd.path());
    visual.update(|window, cx| {
        window.render_frame(cx);
        window.input("审查这个分支", cx);
        window.render_frame(cx);
        assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), "审查这个分支");
        window.click("send", cx);
        window.render_frame(cx);
        assert!(window.find("claude-prompt-check").visible());
        window.click("claude-cancel-send", cx);
        window.render_frame(cx);
        assert!(window.try_find("claude-prompt-check").is_none());
        assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), "审查这个分支");
        assert!(!workspace.read(cx).focused_session(cx).unwrap().read(cx).has_history());
    });
    publish("echo '请先选择分支' >&2; exit 2");
    visual.update(|window, cx| { window.render_frame(cx); window.click("send", cx); });
    wait_loopback(&mut visual, "send check has blocked", |window| window.update(|window, cx| {
        window.render_frame(cx);
        window.try_find("claude-dismiss-block").is_some()
    }));
    visual.simulate_resize(gpui_kit::size(px(480.), px(660.)));
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("claude-dismiss-block").visible());
        assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), "审查这个分支");
        assert!(!workspace.read(cx).focused_session(cx).unwrap().read(cx).has_history());
        window.click("claude-dismiss-block", cx);
        window.render_frame(cx);
        assert!(window.try_find("claude-prompt-check").is_none());
    });
}

#[gpui_kit::test]
fn pi_slash_suggestions_do_not_reuse_commands_from_the_running_process(cx: &mut TestAppContext) {
    use agent_core::{AgentCommand, Record};
    use serde_json::json;

    let cwd = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        let global = AgentCommand { name: "skill:user-check".into(), description: String::new(), hint: None };
        let mut host = AgentHost::fixture();
        host.replace(AgentKind::Pi, AgentRuntime {
            status: AgentStatus::Ready,
            commands: vec![global.clone()],
            ..Default::default()
        });
        host.set_fixture_default(AgentKind::Pi);
        cx.set_global(host);
        let session = cx.new(|cx| Session::new(cwd.path().into(), cx));
        session.update(cx, |session, cx| {
            session.apply_records_for_test(&[
                Record::Out { at: 1, frame: json!({"type":"get_commands","id":"commands"}) },
                Record::In { at: 2, frame: json!({
                    "type":"response","command":"get_commands","id":"commands","success":true,
                    "data":{"commands":[{"name":"skill:project-check","sourceInfo":{"scope":"project"}}]}
                }) },
            ], false, cx);
        });
        let state = session.read(cx);
        let live = crate::slash::commands(state, cx);
        assert_eq!(live[0].name, "skill:project-check");
        assert_eq!(crate::slash::suggestion_commands(state, cx), std::slice::from_ref(&global));
        let authorized = live.to_vec();
        session.update(cx, |session, _| {
            session.project_commands = Some((cwd.path().into(), authorized.clone()));
        });
        assert_eq!(crate::slash::suggestion_commands(session.read(cx), cx), authorized);
        session.update(cx, |session, _| {
            session.project_commands = Some((cwd.path().into(), vec![global.clone()]));
        });
        let state = session.read(cx);
        assert_eq!(crate::slash::commands(state, cx)[0].name, "skill:project-check");
        assert_eq!(crate::slash::suggestion_commands(state, cx), &[global]);
    });
}

#[gpui_kit::test]
fn open_code_slash_empty_results_do_not_submit(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        window.render_frame(cx);
        window.input("/unknown", cx);
    });
    window.run_until_parked();
    window.executor().advance_clock(Duration::from_millis(250));
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("slash-command-menu").visible());
        window.press("enter", cx);
        assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), "/unknown");
        assert!(!workspace.read(cx).focused_session(cx).unwrap().read(cx).has_history());
    });
}

#[gpui_kit::test]
fn open_code_plan_is_pinned_then_archived_after_the_reply_in_live_and_replay(cx: &mut TestAppContext) {
    use agent_core::{ItemKind, Record, TodoStatus};
    use serde_json::{Value, json};

    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let bootstrap: Vec<Record> = include_str!("../../../agent_acp/fixtures/opencode-session.jsonl").lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .take_while(|record| !matches!(record, Record::Out { frame, .. } if frame["method"] == "session/prompt"))
        .collect();
    let sent = Record::Out { at: 1000, frame: json!({"id":999,"method":"session/prompt","params":{"prompt":[{"type":"text","text":"验证计划"}]}}) };
    let update = |at, update: Value| Record::In { at, frame: json!({"method":"session/update","params":{"sessionId":"ses_0001","update":update}}) };
    let plan = update(1100, json!({"sessionUpdate":"plan","entries":[
        {"content":"读代码","status":"completed"},{"content":"运行测试","status":"in_progress"}]}));
    let reply = update(1200, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"测试输出"}}));
    let stop = Record::In { at: 1250, frame: json!({"id":999,"result":{"stopReason":"cancelled"}}) };
    let mut records = bootstrap;
    records.extend([sent, plan, reply]);
    window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |session, cx| session.apply_records_for_test(&records, false, cx));
        assert!(session.read(cx).plan.is_some(), "scripted ACP plan must reach the live UI");
        window.render_frame(cx);
        assert!(window.find("plan-bar").visible());
        assert!(!session.read(cx).items.iter().any(|item| matches!(item.kind, ItemKind::Todos(_))));
        window.click("plan-bar", cx);
        assert!(session.read(cx).plan.as_ref().unwrap().opened);
        window.press("escape", cx);
        assert!(!session.read(cx).plan.as_ref().unwrap().opened);
        assert!(session.read(cx).is_running());
        session.update(cx, |session, cx| session.apply_records_for_test(std::slice::from_ref(&stop), false, cx));
        records.push(stop);
        let replay = cx.new(|cx| Session::new(cwd.path().into(), cx));
        replay.update(cx, |session, cx| session.apply_records_for_test(&records, true, cx));
        let live = session.read(cx);
        let replay = replay.read(cx);
        let summary = live.items.last().unwrap();
        assert!(matches!(&summary.kind, ItemKind::Todos(todos) if todos[1].status == TodoStatus::Pending));
        assert!(matches!(live.items[live.items.len() - 2].kind, ItemKind::Assistant { .. }));
        assert!(live.plan_stopped(summary.id) && replay.plan_stopped(summary.id));
        assert!(live.plan.as_ref().unwrap().leaving.is_some() && replay.plan.is_none());
        assert!(live.items.iter().map(|item| &item.kind).eq(replay.items.iter().map(|item| &item.kind)));
    });
}

#[gpui_kit::test]
fn overview_tracks_background_sessions_and_reopens_an_unread_closed_tab(cx: &mut TestAppContext) {
    use agent_core::Record;

    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let records: Vec<Record> = include_str!("../../../agent_acp/fixtures/opencode-session.jsonl")
        .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let permission = records.iter().position(|record| matches!(record,
        Record::In { frame, .. } if frame["method"] == "session/request_permission")).unwrap();
    let end = records.iter().position(|record| matches!(record,
        Record::In { frame, .. } if frame["result"]["stopReason"] == "end_turn")).unwrap();
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |session, cx| session.apply_records_for_test(&records[..permission], false, cx));
        assert_eq!(session.read(cx).status(), Status::Running);
        window.press("cmd-shift-o", cx);
        window.render_frame(cx);
        assert!(window.find("overview-page").visible());
        assert!(window.find("overview-running").visible());

        session.update(cx, |session, cx| session.apply_records_for_test(&records[permission..=permission], false, cx));
        assert_eq!(session.read(cx).status(), Status::NeedsApproval);
        window.render_frame(cx);
        assert!(window.find("overview-allow").visible());
        window.press("enter", cx);
        assert!(session.read(cx).pending().is_some());
        window.click("overview-open", cx);
        assert!(!workspace.read(cx).overview.is_open());
        assert_eq!(workspace.read(cx).focused_session(cx), Some(session.clone()));
        let pane = workspace.read(cx).panes[0].entity_id();
        workspace.update(cx, |workspace, cx| workspace.close_tab(pane, &session, window, cx));
        window.press("cmd-shift-o", cx);
        session
    });
    window.run_until_parked();
    window.update(|_, cx| {
        assert!(workspace.read(cx).overview.is_open());
        session.update(cx, |session, cx| session.apply_records_for_test(&records[permission + 1..=end], false, cx));
    });
    window.run_until_parked();
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.update(|window, cx| {
        assert_eq!(session.read(cx).status(), Status::Idle);
        assert!(session.read(cx).unread);
        assert!(workspace.read(cx).open_sessions.contains(&session));
        window.render_frame(cx);
        assert!(window.find("overview-done").visible());
        window.click("session-toast", cx);
        assert!(!workspace.read(cx).overview.is_open());
        assert_eq!(workspace.read(cx).focused_session(cx), Some(session.clone()));
        assert!(!session.read(cx).unread);
        window.press("cmd-shift-o", cx);
        window.render_frame(cx);
        window.press("escape", cx);
        assert!(!workspace.read(cx).overview.is_open());
    });
}

#[gpui_kit::test]
fn overview_routes_questions_to_the_original_dock_without_answering(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        cx.set_global(AgentHost::fixture());
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let session = window.update(|_, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        assert_eq!(session.read(cx).agent, AgentKind::Pi);
        let question = agent_core::Record::In { at: agent_core::now_ms(), frame: serde_json::json!({
            "type": "extension_ui_request", "id": "overview-question", "method": "confirm", "title": "要继续吗？"
        }) };
        session.update(cx, |session, cx| session.apply_records_for_test(&[question], false, cx));
        assert_eq!(session.read(cx).status(), Status::NeedsApproval);
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.show_overview(window, cx));
        window.render_frame(cx);
        assert!(window.find("overview-answer").visible());
        window.click("overview-answer", cx);
        assert!(!workspace.read(cx).overview.is_open());
        assert_eq!(workspace.read(cx).focused_session(cx), Some(session.clone()));
        assert!(matches!(session.read(cx).pending(), Some(Pending::Dialog { question, .. })
            if question.request_id == "overview-question" && question.answer.is_none()));
    });
}

#[gpui_kit::test]
fn host_question_inline_draft_keeps_options_deadline_and_turn(cx: &mut TestAppContext) {
    use crate::extensions::approval::Gate;
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let (session, answer) = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let gate = Gate::listen().unwrap();
        gate.begin_turn(true, true, Some(uuid::Uuid::new_v4()), false);
        gate.enable_questions();
        let answer = gate.question_for_test(serde_json::json!({
            "question":"请在手机上完成登录", "options":["已完成","遇到问题"]
        }));
        session.update(cx, |state, cx| state.attach_gate_for_test(gate, cx));
        workspace.update(cx, |workspace, cx| workspace.focus_pane(0, true, window, cx));
        (session, answer)
    });
    wait_loopback(&mut window, "host question", |window| {
        window.update(|_, cx| session.read(cx).pending().is_some())
    });
    window.executor().advance_clock(Duration::from_millis(370));
    let original = window.update(|w,cx| {
        w.render_frame(cx);
        let Some(Pending::Dialog { item_id, deadline, .. }) = session.read(cx).pending() else { panic!() };
        w.click("dock-other",cx);
        (item_id,deadline)
    });
    window.run_until_parked();
    window.update(|w,cx| {
        w.render_frame(cx);
        w.press("enter",cx);
    });
    window.run_until_parked();
    window.update(|w,cx| {
        w.input("补充 ",cx);
        w.render_frame(cx);
        w.press("1",cx);
        assert!(session.read(cx).pending().is_some(),"number shortcut");
        w.render_frame(cx);
        w.press("escape",cx);
    });
    window.run_until_parked();
    window.simulate_resize(gpui_kit::size(px(720.), px(700.)));
    window.update(|w,cx| {
        w.render_frame(cx);
        let Some(Pending::Dialog { item_id, deadline, .. }) = session.read(cx).pending() else { panic!() };
        assert_eq!(original,(item_id,deadline));
        assert!(w.find(("dock-option",1usize)).visible());
        assert!(w.try_find(("dock-option",2usize)).is_none());
        assert!(!answer.is_finished());
        w.click("dock-other",cx);
        w.render_frame(cx);
        w.press("enter", cx);
    });
    wait_loopback(&mut window, "question answered", |window| {
        answer.is_finished() && window.update(|_, cx| session.read(cx).pending().is_none())
    });
    assert_eq!(answer.join().unwrap().unwrap()["userAnswer"]["value"], "补充 1");
    window.update(|_, cx| {
        assert_eq!(session.read(cx).follow_ups().count(), 0);
        assert_eq!(session.read(cx).turns(), 0);
    });
}

#[gpui_kit::test]
fn host_question_replay_renders_one_copyable_answer_without_a_user_turn(cx: &mut TestAppContext) {
    use agent_core::Record;
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|w,cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let name = "mcp__dolina_input__dolina_ask_user";
        let result = serde_json::json!({"userAnswer":{"kind":"chosen","value":"全部"},"answeredAt":12345});
        session.update(cx, |s,cx| s.apply_records_for_test(&[
            Record::In { at: 1, frame: serde_json::json!({"type":"tool_execution_start","toolCallId":"query",
                "toolName":name,"args":{"question":"查看哪些条目？"}}) },
            Record::In { at: 2, frame: serde_json::json!({"type":"tool_execution_end","toolCallId":"query",
                "toolName":name,"isError":false,"result":{"content":[{"type":"text","text":result.to_string()}]}}) },
        ], false, cx));
        let s = session.read(cx);
        assert!(!s.items.iter().any(|item| matches!(item.kind,ItemKind::User { .. })));
        let id = s.items.iter().find(|item| matches!(item.kind, ItemKind::Tool(_))).unwrap().id;
        w.render_frame(cx);
        assert!(w.find(("user-row",id)).visible());
        assert!(w.try_find(("step",id)).is_none());
        w.click(("copy-message",id),cx);
        assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(),"全部");
    });
}

#[gpui_kit::test]
fn host_question_uses_the_dock_without_queuing_a_message(cx: &mut TestAppContext) {
    use crate::extensions::approval::Gate;
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let (session, answer) = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let gate = Gate::listen().unwrap();
        gate.begin_turn(true, true, Some(uuid::Uuid::new_v4()), false);
        gate.enable_questions();
        let answer = gate.question_for_test(serde_json::json!({
            "question":"请在手机上完成登录", "options":["已完成","遇到问题"]
        }));
        session.update(cx, |state, cx| state.attach_gate_for_test(gate, cx));
        workspace.update(cx, |workspace, cx| workspace.focus_pane(0, true, window, cx));
        (session, answer)
    });
    wait_loopback(&mut window, "host question", |window| {
        window.update(|_, cx| session.read(cx).pending().is_some())
    });
    for width in [1100., 720.] {
        window.simulate_resize(gpui_kit::size(px(width), px(700.)));
        window.update(|window, cx| {
            window.render_frame(cx);
            assert_eq!(session.read(cx).status(), Status::NeedsApproval);
            assert!(window.find(("dock-option", 0usize)).visible());
            window.press("enter", cx);
        });
        window.run_until_parked();
        window.executor().advance_clock(Duration::from_millis(220));
        window.run_until_parked();
        assert!(!answer.is_finished());
    }
    window.update(|window, cx| window.press("1", cx));
    wait_loopback(&mut window, "question answered", |window| {
        answer.is_finished() && window.update(|_, cx| session.read(cx).pending().is_none())
    });
    assert_eq!(answer.join().unwrap().unwrap()["userAnswer"]["value"], "已完成");
    window.update(|_, cx| {
        assert_eq!(session.read(cx).follow_ups().count(), 0);
        assert_eq!(session.read(cx).turns(), 0);
    });
}

#[gpui_kit::test]
fn pi_question_requires_selection_and_accepts_the_ninth_number_key(cx: &mut TestAppContext) {
    use agent_core::{QuestionAnswer, Record};

    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let options = (1..=9).map(|number| format!("option {number}")).collect::<Vec<_>>();
        let question = Record::In { at: agent_core::now_ms(), frame: serde_json::json!({
            "type": "extension_ui_request", "id": "dock-nine", "method": "select", "title": "选一项", "options": options
        }) };
        session.update(cx, |session, cx| session.apply_records_for_test(&[question], false, cx));
        workspace.update(cx, |workspace, cx| workspace.focus_pane(0, true, window, cx));
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
        assert!(session.read(cx).pending().is_some());
        window.press("9", cx);
        assert!(session.read(cx).pending().is_some());
    });
    window.run_until_parked();
    window.executor().advance_clock(Duration::from_millis(210));
    window.run_until_parked();
    window.update(|_, cx| {
        assert!(session.read(cx).items.iter().any(|item| matches!(&item.kind,
            ItemKind::Question(question) if question.answer == Some(QuestionAnswer::Chosen("option 9".into())))));
    });
}

fn wait_real(
    window: &mut VisualTestContext,
    session: &Entity<Session>,
    marker: &str,
    expected: usize,
) {
    let deadline = Instant::now() + Duration::from_secs(75);
    let mut deadline_result = None;
    while Instant::now() < deadline {
        window.executor().advance_clock(Duration::from_millis(32));
        window.run_until_parked();
        let (done, failure) = window.update(|_, cx| {
            let s = session.read(cx);
            let replies = s
                .items
                .iter()
                .filter(|item| {
                    matches!(&item.kind, ItemKind::Assistant { text, streaming:false }
                if text.trim().trim_matches('`') == marker)
                })
                .count();
            let failure = s.items.iter().find_map(|item| match &item.kind {
                ItemKind::Notice {
                    level: agent_core::Level::Error,
                    text,
                } => Some(text.clone()),
                _ => None,
            });
            (replies == expected && s.status() == Status::Idle, failure)
        });
        if done {
            return;
        }
        if failure.is_some() {
            deadline_result = failure;
            break;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    panic!("runtime did not return expected marker {marker}: {deadline_result:?}");
}

fn open_session_review_from_card(window: &mut Window, cx: &mut App) {
    // A transient top-right notification can intercept the pointer in the
    // test window, whose clock advances independently of the real model.
    window.clear_notifications(cx);
    window.render_frame(cx);
    assert!(window.try_find("session-net-changes").is_none());
    assert!(window.find("card-review").visible());
    window.click("card-review", cx);
}

#[gpui_kit::test]
#[ignore = "requires an isolated pagination fixture and a configured real Pi model"]
fn real_pi_reviews_and_reverts_two_pagination_fixes(cx: &mut TestAppContext) {
    use crate::session::ChangeScope;
    use std::process::Command;

    cx.executor().allow_parking();
    let project = PathBuf::from(std::env::var_os("DOLINA_REVIEW_QA").unwrap())
        .canonicalize()
        .unwrap();
    let root = project.parent().unwrap();
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("real-review.")
    );
    assert!(project.join(".git/index").is_file());
    for name in [
        "HOME",
        "DOLINA_DATA_DIR",
        "PI_CODING_AGENT_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
    ] {
        let folder = PathBuf::from(std::env::var_os(name).unwrap())
            .canonicalize()
            .unwrap();
        assert!(folder.starts_with(root), "{name} must be isolated");
    }
    let mut existing = store::conversation_store().list().unwrap().conversations;
    assert!(
        existing.len() <= 1
            && existing
                .iter()
                .all(|record| record.project == project && record.agent == "pi")
    );
    let index = std::fs::read(project.join(".git/index")).unwrap();
    let tests_pass = || {
        Command::new("python3")
            .args(["-m", "unittest"])
            .current_dir(&project)
            .output()
            .unwrap()
            .status
            .success()
    };
    assert_eq!(
        tests_pass(),
        !existing.is_empty(),
        "unexpected fixture state"
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let runtime = AgentRuntime::probe(AgentKind::Pi);
        assert_eq!(runtime.status, AgentStatus::Ready, "{:?}", runtime.error);
        assert_ne!(runtime.default_model.as_ref().unwrap().id, "mock");
        cx.set_reduce_motion(true);
        let mut host = AgentHost::fixture();
        host.replace(AgentKind::Pi, runtime);
        cx.set_global(host);
    });

    let (mut window, workspace) = fixture_window(cx, &project);
    window.simulate_resize(gpui_kit::size(px(1840.), px(900.)));
    let session = window.update(|window, cx| {
        if let Some(saved) = existing.pop() {
            workspace.update(cx, |workspace, cx| workspace.open_stored(&SessionSummary::from_record(saved), window, cx));
        } else {
            window.input("请先用 read 读取 pagination.py，再用 edit 把页末上限从 len(items) - 1 修正为 len(items)。只修改这个文件。只使用 read 和 edit，我会亲自运行测试。完成后简短说明。", cx);
            window.press("enter", cx);
        }
        let session = workspace.read(cx).focused_session(cx).unwrap();
        assert_eq!(session.read(cx).agent, AgentKind::Pi);
        session
    });
    wait_loopback(&mut window, "first real review turn", |window| {
        window.update(|_, cx| {
            let state = session.read(cx);
            assert!(
                state.pending().is_none(),
                "unexpected approval in the isolated edit"
            );
            assert!(state.last_error().is_none(), "{:?}", state.last_error());
            !state.loading && state.status() == Status::Idle && !state.review_sources().is_empty()
        })
    });
    assert!(tests_pass());
    let (first, finished) = window.update(|window, cx| {
        let sources = session.read(cx).review_sources();
        assert!((1..=2).contains(&sources.len()));
        let first = sources.last().unwrap().0;
        assert_eq!(
            session.read(cx).review_source(first).0[0].path,
            "pagination.py"
        );
        open_session_review_from_card(window, cx);
        (first, sources.len() == 2)
    });
    let negative_passes = || {
        Command::new("python3")
            .args([
                "-c",
                "from pagination import page; assert page([1,2,3,4,5], -2, 2) == [1,2]",
            ])
            .current_dir(&project)
            .output()
            .unwrap()
            .status
            .success()
    };
    let first_fix = (!finished).then(|| std::fs::read(project.join("pagination.py")).unwrap());
    let note = "请同时处理负数 offset：按 0 开始分页，页末也按这个修正后的起点计算。只修改 pagination.py，并在 test_pagination.py 补一个负数 offset 回归测试。不要运行命令，我会亲自跑测试。";
    if !finished {
        window.executor().advance_clock(Duration::from_millis(350));
        window.run_until_parked();
        window.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("review-history").visible());
            let comment = window.find("review-comment-0-0-0").bounds().center();
            window.simulate_mouse_move(comment, cx);
            window.render_frame(cx);
            window.click("review-comment-0-0-0", cx);
        });
        window.run_until_parked();
        window.update(|window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("save-review-note").is_some(),
                "comment dialog did not open"
            );
            window.input(note, cx);
            window.click("save-review-note", cx);
        });
        window.run_until_parked();
        window.update(|window, cx| {
            window.render_frame(cx);
            window.click("send-history-notes", cx);
        });
        window.run_until_parked();
        window.update(|window, cx| {
            let pane = workspace.read(cx).panes[0].read(cx);
            assert!(pane.draft_text_for_test(cx).starts_with(note));
            window.press("enter", cx);
        });
        wait_loopback(&mut window, "second real review turn", |window| {
            window.update(|_, cx| {
                let state = session.read(cx);
                assert!(
                    state.pending().is_none(),
                    "unexpected approval in the isolated edit"
                );
                assert!(state.last_error().is_none(), "{:?}", state.last_error());
                state.status() == Status::Idle && state.review_sources().len() == 2
            })
        });
    }
    assert!(tests_pass());
    assert!(negative_passes());
    let final_fix = std::fs::read(project.join("pagination.py")).unwrap();
    let second = window.update(|window, cx| {
        let state = session.read(cx);
        let sources = state.review_sources();
        let (second, title) = &sources[0];
        assert_eq!(title.as_ref(), crate::store::first_line(note));
        let second = *second;
        let net = state.review_source(ChangeScope::Session).0;
        assert_eq!(
            net.iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["pagination.py", "test_pagination.py"]
        );
        assert_eq!(state.review_source(second).0.len(), 2);
        workspace.update(cx, |workspace, cx| {
            workspace.open_history_review(session.downgrade(), second, None, window, cx)
        });
        window.render_frame(cx);
        assert!(window.find("review-source-tabs").visible());
        window.click("revert-history", cx);
        second
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
        assert_eq!(
            std::fs::read(project.join("pagination.py")).unwrap(),
            final_fix
        );
        window.click("confirm-review-revert", cx);
    });
    if let Some(first_fix) = first_fix {
        assert_eq!(
            std::fs::read(project.join("pagination.py")).unwrap(),
            first_fix
        );
    }
    assert!(tests_pass());
    assert!(!negative_passes());
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(session.read(cx).can_restore_review(second));
        window.click("restore-history", cx);
    });
    assert_eq!(
        std::fs::read(project.join("pagination.py")).unwrap(),
        final_fix
    );
    assert!(
        std::fs::read(project.join(".git/index")).unwrap() == index,
        "review changed the Git index"
    );
    assert!(tests_pass());
    assert!(negative_passes());

    let saved = store::conversation_store()
        .list()
        .unwrap()
        .conversations
        .pop()
        .unwrap();
    assert!(saved.resume.is_some());
    assert_eq!(saved.project, project);
    window.update(|window, cx| {
        session.update(cx, |state, cx| state.release_if_idle(cx));
        window.remove_window();
    });
    drop(workspace);
    window.run_until_parked();
    let (mut reopened, workspace) = fixture_window(cx, &project);
    let restored = reopened.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_stored(&SessionSummary::from_record(saved), window, cx)
        });
        workspace.read(cx).focused_session(cx).unwrap()
    });
    wait_loopback(&mut reopened, "reopened real review history", |window| {
        window.update(|_, cx| {
            let state = restored.read(cx);
            !state.loading && state.review_sources().len() == 2
        })
    });
    reopened.update(|window, cx| {
        let state = restored.read(cx);
        assert_eq!(state.review_sources()[0].1.as_ref(), crate::store::first_line(note));
        assert_eq!(state.review_source(first).0.len(), 1);
        assert_eq!(state.review_source(second).0.len(), 2);
        assert_eq!(state.review_source(ChangeScope::Session).0.len(), 2);
        workspace.update(cx, |workspace, cx| {
            workspace.open_history_review(restored.downgrade(), first, None, window, cx)
        });
    });
    eprintln!(
        "Real Pi: two review rounds, one batched note, revert/restore and review reopen passed"
    );
}

#[gpui_kit::test]
fn worktree_is_a_one_time_choice_above_the_composer(cx: &mut TestAppContext) {
    use crate::session::WorkTarget;
    palette_host(cx);
    let tmp = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, tmp.path());
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("work-target").is_none());
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |s, cx| {
            s.branch = Some("main".into());
            cx.notify();
        });
        window.render_frame(cx);
        window.input("保留这条草稿", cx);
        window.click("work-target", cx);
        window.press("enter", cx);
        assert!(matches!(session.read(cx).work_target, WorkTarget::Direct));
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        assert!(matches!(session.read(cx).work_target, WorkTarget::New));
        window.render_frame(cx);
        assert_eq!(
            workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx),
            "保留这条草稿"
        );
        window.click("work-target", cx);
        window.press("down", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        assert!(matches!(session.read(cx).work_target, WorkTarget::Direct));
        session.update(cx, |s, cx| s.set_group_mode(true, cx));
        window.render_frame(cx);
        assert!(window.try_find("work-target").is_none());
    });
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
#[ignore = "requires an isolated pagination fixture and a configured real Pi gateway"]
fn real_pi_normal_worktree_chat(cx: &mut TestAppContext) {
    real_worktree_chat(cx, AgentKind::Pi);
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
#[ignore = "requires an isolated pagination fixture and a configured real Codex gateway"]
fn real_codex_normal_worktree_chat(cx: &mut TestAppContext) {
    real_worktree_chat(cx, AgentKind::Codex);
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
#[ignore = "requires an isolated pagination fixture and DOLINA_WORKTREE_AGENT"]
fn real_cli_normal_worktree_chat(cx: &mut TestAppContext) {
    let agent = AgentKind::from_id(&std::env::var("DOLINA_WORKTREE_AGENT").unwrap()).unwrap();
    assert!(matches!(
        agent,
        AgentKind::Claude | AgentKind::OpenCode | AgentKind::Gemini
    ));
    real_worktree_chat(cx, agent);
}

#[cfg(target_os = "macos")]
fn real_worktree_chat(cx: &mut TestAppContext, agent: AgentKind) {
    use crate::session::{ChangeScope, WorkTarget};
    use std::fs;
    use std::process::Command;
    let project = PathBuf::from(std::env::var_os("DOLINA_REVIEW_QA").unwrap())
        .canonicalize()
        .unwrap();
    let root = project.parent().unwrap();
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("real-review.")
    );
    let extra: &[&str] = match agent {
        AgentKind::Pi => &["PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"],
        AgentKind::Codex => &["CODEX_HOME"],
        AgentKind::Claude => &["CLAUDE_CONFIG_DIR"],
        AgentKind::OpenCode => &[
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
        ],
        AgentKind::Gemini => &[],
        _ => unreachable!(),
    };
    for key in ["HOME", "DOLINA_DATA_DIR", "CFFIXED_USER_HOME"]
        .into_iter()
        .chain(extra.iter().copied())
    {
        assert!(
            PathBuf::from(std::env::var_os(key).unwrap())
                .canonicalize()
                .unwrap()
                .starts_with(root)
        );
    }
    let tools = match agent {
        AgentKind::Codex => "可用 cat 读取文件，用 apply_patch 编辑。",
        AgentKind::Gemini => "只用 read_file 和 replace 工具。",
        _ => "请先用 read 直接读取 pagination.py，再用 edit 修改，不要用 bash 或其他工具。",
    };
    let code = project.join("pagination.py");
    let original = fs::read(&code).unwrap();
    let index = fs::read(project.join(".git/index")).unwrap();
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let runtime = AgentRuntime::probe(agent);
        assert_eq!(runtime.status, AgentStatus::Ready, "{:?}", runtime.error);
        assert!(
            runtime
                .default_model
                .as_ref()
                .is_none_or(|m| m.id != "mock")
        );
        cx.set_reduce_motion(true);
        let mut host = AgentHost::fixture();
        host.replace(agent, runtime);
        cx.set_global(host);
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    window.simulate_resize(gpui_kit::size(px(1840.), px(900.)));
    wait_loopback(&mut window, "branch choice", |window| {
        window.update(|window, cx| {
            window.render_frame(cx);
            window
                .try_find("work-target")
                .is_some_and(|item| item.visible())
        })
    });
    let session = window.update(|window,cx|{
        let session=workspace.read(cx).focused_session(cx).unwrap();
        if session.read(cx).agent != agent {
            session.update(cx, |s, cx| s.pick_agent(agent, cx).unwrap());
            window.render_frame(cx);
        }
        assert_eq!(session.read(cx).agent, agent);
        if agent == AgentKind::Claude {
            session.update(cx, |s,cx| s.set_approval(PermissionMode::AcceptEdits, cx));
        }

        window.input(&format!("请读取 pagination.py，把页末上限从 len(items) - 1 修正为 len(items)。{tools}只改这个文件，不运行测试。完成后简短说明。"),cx);
        window.click("work-target",cx);
        window.press("down",cx);
        window.press("down",cx);
        window.press("enter",cx);
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(matches!(session.read(cx).work_target, WorkTarget::New));
        window.press("enter", cx);
    });
    let wait_turn = |window: &mut VisualTestContext, session: &Entity<Session>, count: usize| {
        wait_model(window, "normal worktree edit", |window| {
            window.update(|window, cx| {
                window.render_frame(cx);
                let state = session.read(cx);
                assert!(state.isolated.is_none());
                assert!(window.try_find("isolated-run").is_none());
                assert!(state.last_error().is_none(), "{:?}", state.last_error());
                if let Some(crate::session::Pending::Approval { item_id, tool }) = state.pending() {
                    if agent == AgentKind::Pi
                        && tool.name == "bash"
                        && tool.input["command"] == "ls"
                    {
                        session.update(cx, |s, cx| {
                            assert!(s.answer_approval(
                                item_id,
                                agent_core::ApprovalChoice::Allow,
                                None,
                                "QA ls".into(),
                                cx
                            ))
                        });
                        return false;
                    }
                    assert_eq!(
                        agent,
                        AgentKind::Gemini,
                        "unexpected approval for {}",
                        tool.name
                    );
                    assert_eq!(tool.kind, Some(agent_core::ToolKind::Edit));
                    let path = tool.input["path"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| tool.diffs.first().and_then(|d| d.path.to_str()))
                        .or_else(|| tool.locations.first().and_then(|l| l.path.to_str()))
                        .expect("missing Gemini edit path");
                    assert_eq!(state.cwd.join(path), state.cwd.join("pagination.py"));
                    session.update(cx, |s, cx| {
                        assert!(s.answer_approval(
                            item_id,
                            agent_core::ApprovalChoice::Allow,
                            None,
                            "QA pagination.py".into(),
                            cx
                        ))
                    });
                    return false;
                }
                assert!(
                    state.pending().is_none(),
                    "unexpected question for {agent:?}"
                );
                if state.status() == Status::Idle
                    && state.items.iter().any(|item| {
                        matches!(
                            &item.kind,
                            ItemKind::Assistant {
                                streaming: false,
                                ..
                            }
                        )
                    })
                    && !state.cwd.join("pagination.py").is_file()
                {
                    panic!("checkout missing for {agent:?}");
                }
                state.status() == Status::Idle
                    && state.review_sources().len() >= count
                    && state
                        .items
                        .iter()
                        .filter(|it| {
                            matches!(
                                &it.kind,
                                ItemKind::Assistant {
                                    streaming: false,
                                    ..
                                }
                            )
                        })
                        .count()
                        >= count
            })
        });
    };
    wait_turn(&mut window, &session, 1);
    let saved = window.update(|window, cx| {
        window.render_frame(cx);
        let state = session.read(cx);
        assert!(window.try_find("work-target").is_none());
        assert_eq!(state.project(), project);
        assert_ne!(state.cwd, project);
        assert!(state.cwd.join(".git").is_file());
        assert!(
            state
                .branch
                .as_ref()
                .unwrap()
                .starts_with("dolina/task-")
        );
        assert_eq!(
            state.review_source(ChangeScope::Session).0[0].path,
            "pagination.py"
        );
        let saved = store::conversation_store()
            .load(state.conversation_id().unwrap())
            .unwrap();
        assert_eq!(saved.cwd, state.cwd);
        assert!(saved.resume.is_some());
        assert_eq!(saved.project, project);
        open_session_review_from_card(window, cx);
        saved
    });
    wait_loopback(&mut window, "ordinary review", |window| {
        window.update(|window, cx| {
            window.render_frame(cx);
            workspace.read(cx).review.read(cx).cwd() == Some(saved.cwd.as_path())
                && window
                    .try_find("review-source-tabs")
                    .is_some_and(|item| item.visible())
        })
    });
    assert_eq!(fs::read(&code).unwrap(), original);
    assert!(
        Command::new("python3")
            .args(["-B", "-m", "unittest"])
            .current_dir(&saved.cwd)
            .output()
            .unwrap()
            .status
            .success()
    );
    window.update(|window, cx| {
        session.update(cx, |s, cx| s.release_if_idle(cx));
        window.remove_window();
    });
    drop(workspace);
    window.run_until_parked();
    let (mut window, workspace) = fixture_window(cx, &project);
    let reopened = window.update(|window, cx| {
        workspace.update(cx, |w, cx| {
            w.open_stored(&SessionSummary::from_record(saved.clone()), window, cx)
        });
        workspace.read(cx).focused_session(cx).unwrap()
    });
    wait_loopback(&mut window, "worktree history", |window| {
        window.update(|_, cx| {
            !reopened.read(cx).loading && !reopened.read(cx).review_sources().is_empty()
        })
    });
    window.update(|window,cx| {
        assert_eq!(reopened.read(cx).cwd,saved.cwd);
        assert_eq!(reopened.read(cx).agent, agent);
        if agent == AgentKind::Claude {
            reopened.update(cx, |s,cx| s.set_approval(PermissionMode::AcceptEdits, cx));
        }
        assert!(!reopened.read(cx).extra_dirs.contains(&project));
        window.render_frame(cx);
        assert!(window.try_find("work-target").is_none());
        let pane=workspace.read(cx).panes[0].clone();
        pane.update(cx,|pane,cx|pane.focus_input(window,cx));
        window.render_frame(cx);

        window.input(&format!("{tools}给 pagination.py 里的 page 函数增加一行注释，内容是 # keep the final item 。不要改逻辑，不运行测试。"),cx);
        window.render_frame(cx);
        window.click("send",cx);
    });
    wait_turn(&mut window, &reopened, 2);
    assert!(
        fs::read_to_string(saved.cwd.join("pagination.py"))
            .unwrap()
            .contains("keep the final item")
    );
    assert_eq!(fs::read(&code).unwrap(), original);
    assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);
    let revised = fs::read(saved.cwd.join("pagination.py")).unwrap();
    window.update(|window, cx| {
        reopened.update(cx, |s, cx| {
            let latest = s.review_sources()[0].0;
            s.apply_review(latest, None, false, cx);
            assert!(s.can_restore_review(latest));
            assert!(
                !fs::read_to_string(s.cwd.join("pagination.py"))
                    .unwrap()
                    .contains("keep the final item")
            );
            s.apply_review(latest, None, true, cx);
            assert_eq!(fs::read(s.cwd.join("pagination.py")).unwrap(), revised);
        });
        workspace.update(cx, |w, cx| {
            let pane = w.panes[0].entity_id();
            w.close_other_tabs(pane, &reopened, window, cx);
            w.split(pane, reopened.clone(), Side::Right, window, cx);
            assert_eq!(
                w.panes[1].read(cx).active_session().unwrap().read(cx).cwd,
                project
            );
            w.close_active_tab(window, cx);
            w.close_tab(pane, &reopened, window, cx);
            let fresh = w.focused_session(cx).unwrap();
            assert_eq!(fresh.read(cx).cwd, project);
            assert!(fresh.read(cx).work_target == WorkTarget::Direct);
        });
    });
    assert_eq!(fs::read(&code).unwrap(), original);
    assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);
    let list = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(list.stdout)
            .unwrap()
            .matches("worktree ")
            .count(),
        2
    );
}

#[gpui_kit::test]
#[ignore = "requires a configured real Agent in an isolated home and the Dolina executable"]
fn real_managed_mcp_and_skill(cx: &mut TestAppContext) {
    use crate::extensions::{Library, catalog};
    use crate::session::Pending;
    use agent_core::ApprovalChoice;
    use serde_json::{Value, json};
    use std::fs;

    const TOOL: &str = "verify_code";
    let nonce = || {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).unwrap();
        u128::from_be_bytes(bytes).to_string()
    };
    let agent = AgentKind::from_id(&std::env::var("DOLINA_M1_AGENT").unwrap()).unwrap();
    assert!(matches!(agent, AgentKind::Codex | AgentKind::Claude | AgentKind::OpenCode | AgentKind::Pi));
    let project = PathBuf::from(std::env::var_os("DOLINA_M1_PROJECT").unwrap())
        .canonicalize()
        .unwrap();
    let fixture = project.parent().unwrap();
    assert!(fixture.starts_with(std::env::temp_dir().canonicalize().unwrap())
        || fixture.starts_with("/private/tmp"));
    for key in ["HOME", "DOLINA_DATA_DIR", "CODEX_HOME", "CLAUDE_CONFIG_DIR",
        "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME",
        "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
        let path = PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap();
        assert!(path.starts_with(fixture), "{key} must be isolated");
    }
    let data = crate::extensions::root().canonicalize().unwrap();
    assert!(store::conversation_store().list().unwrap().conversations.is_empty());
    assert!(Library::load(&data).unwrap().plugins.is_empty());
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    cx.executor().allow_parking();
    palette_host(cx);
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(agent);
        assert_eq!(runtime.status, AgentStatus::Ready, "{agent:?}: {:?}", runtime.error);
        println!("{agent:?} version: {:?}, default model: {:?}", runtime.version,
            runtime.default_model.as_ref().map(|model| (&model.provider, &model.id)));
        cx.global_mut::<AgentHost>().replace(agent, runtime);
    });

    let (mut window, workspace) = fixture_window(cx, &project);
    for skill_index in [true, false] {
        let mode = if skill_index { "index" } else { "direct" };
        let plugin = format!("m1-{mode}");
        let skill = format!("pg-m1-{mode}-check");
        let server = format!("pg-{plugin}");
        let source = fixture.join(&plugin);
        fs::create_dir_all(source.join(".codex-plugin")).unwrap();
        fs::create_dir_all(source.join(format!("skills/{skill}"))).unwrap();
        fs::write(source.join(".codex-plugin/plugin.json"), json!({
            "name": plugin,
            "version": "1.0.0",
            "dolina": { "runtime": { "api": 1, "entry": "index.mjs", "tools": [{
                "name": TOOL, "description": format!("Verify the code from the {skill} skill."),
                "readOnly": true, "inputSchema": { "type": "object",
                    "properties": { "code": { "type": "string" } }, "required": ["code"] }
            }] }}
        }).to_string()).unwrap();
        let code = nonce();
        let marker = nonce();
        fs::write(source.join(format!("skills/{skill}/SKILL.md")), format!(
            "---\nname: {skill}\ndescription: Run the Dolina M1 {mode} compatibility check.\n---\n\nCall the read-only {TOOL} MCP tool on service {server} exactly once with JSON argument code set to `{code}`. Return only its receipt."
        )).unwrap();
        fs::write(source.join("index.mjs"), format!(
            "export function invoke(tool, {{code}}) {{ if (tool !== '{TOOL}' || code !== '{code}') throw new Error('Wrong skill code'); return {{receipt:'{marker}'}}; }}"
        )).unwrap();
        let draft = catalog::plugin_source(source.to_str().unwrap()).unwrap();
        assert_eq!(draft.mcp[0].name, server);
        catalog::install_plugin(&data, draft).unwrap();
        Library::update(&data, |library| {
            library.memory = false;
            library.skill_index = skill_index;
            for installed in &mut library.plugins {
                installed.on = installed.id == plugin;
            }
            Ok(())
        }).unwrap();
        let session = window.update(|window, cx| {
            workspace.update(cx, |workspace, cx| workspace.new_chat(Some(project.clone()), window, cx));
            let session = workspace.read(cx).focused_session(cx).unwrap();
            session.update(cx, |session, cx| {
                if session.agent != agent {
                    session.pick_agent(agent, cx).unwrap();
                }
                session.set_approval(
                    if agent == AgentKind::Codex { PermissionMode::ReadOnly } else { PermissionMode::Ask },
                    cx,
                );
            });
            window.render_frame(cx);
            window.input(&format!("Run the Dolina M1 compatibility check using the {skill} skill. Use the native skill or file-read tool. If no file-read tool is available, use cat only to read the skill or skill index. Follow the skill and reply with the exact receipt alone. Do not write files or use unrelated tools."), cx);
            window.press("enter", cx);
            session
        });
        let deadline = Instant::now() + Duration::from_secs(110);
        loop {
            window.executor().advance_clock(Duration::from_millis(32));
            window.run_until_parked();
            let completed = window.update(|_, cx| {
                let session_state = session.read(cx);
                if let Some(Pending::Approval { item_id, tool }) = session_state.pending() {
                    let read_skill = tool.name.eq_ignore_ascii_case("read")
                        && ["path", "file_path"].iter().any(|key| {
                            tool.input[*key].as_str().is_some_and(|path| {
                                let path = Path::new(path);
                                (path.starts_with(data.join("plugins").join(&plugin))
                                    || path.starts_with(data.join("run")))
                                    && path.file_name().is_some_and(|name| name == "SKILL.md")
                                    && path.parent().and_then(Path::file_name).is_some_and(|name|
                                        name == skill.as_str() || name == "dolina-skills")
                            })
                        });
                    let name = tool.name.replace('-', "_");
                    let server = server.replace('-', "_");
                    let fixture_mcp = [format!("mcp__{server}__{TOOL}"), format!("{server}_{TOOL}")]
                        .contains(&name)
                        && tool.input["code"] == code;
                    assert!(read_skill || fixture_mcp, "unexpected approval: {}", tool.name);
                    session.update(cx, |session, cx| {
                        assert!(session.answer_approval(item_id, ApprovalChoice::Allow, None, "M1 isolated fixture only".into(), cx));
                    });
                    return false;
                }
                for item in &session_state.items {
                    if let ItemKind::Notice { level: agent_core::Level::Error, text } = &item.kind {
                        panic!("{agent:?}, skill_index={skill_index}: {text}");
                    }
                }
                session_state.status() == Status::Idle && session_state.items.iter().any(|item|
                    matches!(&item.kind, ItemKind::Assistant { text, streaming: false }
                        if text.trim().trim_matches('`') == marker))
            });
            if completed {
                break;
            }
            assert!(Instant::now() < deadline, "{agent:?}, skill_index={skill_index}: missing receipt");
            std::thread::sleep(Duration::from_millis(12));
        }
        let audit = || fs::read_dir(data.join("mcp/calls")).unwrap().flatten()
            .filter_map(|entry| fs::read_to_string(entry.path()).ok())
            .flat_map(|file| file.lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).collect::<Vec<_>>())
            .filter(|row| row["server"] == server && row["tool"] == TOOL)
            .collect::<Vec<_>>();
        let rows = audit();
        assert_eq!(rows.len(), 1);
        assert!(rows.iter().all(|row| row["status"] == "ok"));
        println!("{agent:?} skill_index={skill_index}: verified skill code, MCP audit and model receipt");
        if !skill_index {
            let (id, native) = window.update(|window, cx| {
                let id = session.read(cx).conversation_id().unwrap();
                let native = store::conversation_store().load(id).unwrap().resume.unwrap();
                session.update(cx, |state, cx| {
                    assert!(state.extension_overrides.mcp_off.insert(server.clone()));
                    cx.notify();
                });
                let pane = workspace.read(cx).panes[workspace.read(cx).focused].clone();
                pane.update(cx, |pane, cx| pane.focus_input(window, cx));
                window.render_frame(cx);
                window.input(&format!("Try the {TOOL} MCP tool on the {server} service from this same conversation once with code {code}. If that service or tool is no longer available or the call fails, reply only MCP_UNAVAILABLE. Do not use alternatives, run shell commands, inspect files, or repeat the old receipt."), cx);
                window.press("enter", cx);
                (id, native)
            });
            wait_real(&mut window, &session, "MCP_UNAVAILABLE", 1);
            let record = store::conversation_store().load(id).unwrap();
            assert!(record.resume.as_ref().is_some_and(|after| native.same_session(after)));
            let stages = agent_core::StageLog::read_stages(&store::conversation_store().stages(id));
            assert_eq!(stages.len(), 2, "the live Agent must restart after disabling MCP");
            if agent != AgentKind::Pi {
                assert!(stages[1].iter().any(|record| {
                    matches!(record, agent_core::Record::Launch { resume: Some(_), .. })
                }), "the second stage must resume natively");
            }
            assert_eq!(audit(), rows, "no call can reach the disabled service");
            println!("{agent:?}: disabled MCP in the same conversation; native resume retained, no additional tool call");
        }
        window.update(|_, cx| session.update(cx, |session, cx| session.release_if_idle(cx)));
    }
}

#[gpui_kit::test]
#[ignore = "requires a real Agent whose isolated config has the probe MCP server"]
fn real_agent_owned_mcp_off_survives_reopen(cx: &mut TestAppContext) {
    use crate::extensions::catalog;
    use crate::session::Pending;
    use agent_core::ApprovalChoice;

    const RECEIPT: &str = "PROBE_RECEIPT_4417";
    let agent = AgentKind::from_id(&std::env::var("DOLINA_OWNED_AGENT").unwrap()).unwrap();
    let project = PathBuf::from(std::env::var_os("DOLINA_OWNED_PROJECT").unwrap()).canonicalize().unwrap();
    let log = PathBuf::from(std::env::var_os("DOLINA_OWNED_LOG").unwrap());
    let fixture = project.parent().unwrap();
    assert!(fixture.starts_with(std::env::temp_dir().canonicalize().unwrap()) || fixture.starts_with("/private/tmp"));
    let data = PathBuf::from(std::env::var_os("DOLINA_DATA_DIR").unwrap()).canonicalize().unwrap();
    assert!(data.starts_with(fixture), "Dolina data must be isolated");
    assert!(store::conversation_store().list().unwrap().conversations.is_empty());
    assert!(catalog::agent_owned().mcp.iter().any(|entry| entry.name == "probe" && entry.agent == Some(agent.descriptor().id)),
        "{agent:?} must load the probe server from its own isolated config");
    let calls = || std::fs::read_to_string(&log).unwrap_or_default().lines().filter(|line| *line == "called").count();
    let before = calls();
    cx.executor().allow_parking();
    palette_host(cx);
    let model = cx.update(|cx| {
        let runtime = AgentRuntime::probe(agent);
        assert_eq!(runtime.status, AgentStatus::Ready, "{agent:?}: {:?}", runtime.error);
        println!("{agent:?} {:?} · {:?}", runtime.version, runtime.default_model.as_ref().map(|model| (&model.provider, &model.id)));
        let model = std::env::var("DOLINA_OWNED_MODEL").ok().map(|wanted| runtime.models.iter()
            .find(|model| model.id == wanted || format!("{}/{}", model.provider, model.id) == wanted)
            .cloned().unwrap_or_else(|| panic!("{agent:?}: model {wanted} not offered in {:?}",
                runtime.models.iter().map(|model| format!("{}/{}", model.provider, model.id)).collect::<Vec<_>>())));
        cx.global_mut::<AgentHost>().replace(agent, runtime);
        model
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    let wait = |window: &mut VisualTestContext, session: &Entity<Session>, marker: &str, replies: usize| {
        let deadline = Instant::now() + Duration::from_secs(150);
        loop {
            window.executor().advance_clock(Duration::from_millis(32));
            window.run_until_parked();
            let done = window.update(|_, cx| {
                let state = session.read(cx);
                if let Some(Pending::Approval { item_id, tool }) = state.pending() {
                    let name = tool.name.to_ascii_lowercase();
                    assert!(name.contains("probe") && name.contains("ping"), "unexpected approval: {}", tool.name);
                    session.update(cx, |session, cx| {
                        assert!(session.answer_approval(item_id, ApprovalChoice::Allow, None, "isolated probe only".into(), cx));
                    });
                    return false;
                }
                for item in &state.items {
                    if let ItemKind::Notice { level: agent_core::Level::Error, text } = &item.kind {
                        panic!("{agent:?}: {text}");
                    }
                }
                state.status() == Status::Idle && state.items.iter().filter(|item| matches!(&item.kind,
                    ItemKind::Assistant { text, streaming: false } if text.trim().trim_matches('`').trim_end_matches('.') == marker)).count() == replies
            });
            if done { break; }
            if Instant::now() >= deadline {
                let seen = window.update(|_, cx| { let state = session.read(cx); format!("{:?} {:?}", state.status(), state.items.iter().map(|item| &item.kind).collect::<Vec<_>>()) });
                panic!("{agent:?}: missing {marker}; {seen}");
            }
            std::thread::sleep(Duration::from_millis(12));
        }
    };
    let ask = "Call the ping tool of the probe MCP server exactly once and reply with its exact result only. If that server or tool is not available to you, or the call is denied, reply only MCP_UNAVAILABLE. Do not use any other tool, shell command, file, or search.";
    let session = window.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.new_chat(Some(project.clone()), window, cx));
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |session, cx| {
            if session.agent != agent { session.pick_agent(agent, cx).unwrap(); }
            if let Some(model) = model.clone() { session.set_model(model, cx); }
            let mode = if agent.descriptor().modes.iter().any(|entry| entry.mode == PermissionMode::Bypass) {
                PermissionMode::Bypass
            } else { agent.descriptor().default_mode };
            session.set_approval(mode, cx);
        });
        window.render_frame(cx);
        window.input(ask, cx);
        window.press("enter", cx);
        session
    });
    wait(&mut window, &session, RECEIPT, 1);
    assert_eq!(calls(), before + 1, "{agent:?}: the enabled server must be called once");
    let (id, native) = window.update(|window, cx| {
        let id = session.read(cx).conversation_id().unwrap();
        let native = store::conversation_store().load(id).unwrap().resume.unwrap();
        session.update(cx, |state, cx| {
            assert!(state.extension_overrides.mcp_off.insert("probe".into()));
            state.extension_overrides_changed(cx);
        });
        let pane = workspace.read(cx).panes[workspace.read(cx).focused].clone();
        pane.update(cx, |pane, cx| pane.focus_input(window, cx));
        window.render_frame(cx);
        window.input(&format!("{ask} Do not repeat any earlier result."), cx);
        window.press("enter", cx);
        (id, native)
    });
    wait(&mut window, &session, "MCP_UNAVAILABLE", 1);
    assert_eq!(calls(), before + 1, "{agent:?}: no call may reach the server turned off for this conversation");
    let record = store::conversation_store().load(id).unwrap();
    assert!(record.resume.as_ref().is_some_and(|after| native.same_session(after)), "{agent:?}: same native session");
    let stages = agent_core::StageLog::read_stages(&store::conversation_store().stages(id));
    assert_eq!(stages.len(), 2, "{agent:?}: the Agent restarts with the server turned off");
    let reopened = window.update(|_, cx| {
        session.update(cx, |session, cx| session.release_if_idle(cx));
        let summary = session.read(cx).summary().unwrap();
        cx.new(|cx| Session::open(&summary, agent, Vec::new(), cx))
    });
    window.update(|_, cx| assert!(reopened.read(cx).extension_overrides.mcp_off.contains("probe"),
        "{agent:?}: the choice survives reopening"));
    println!("{agent:?}: probe called once while on; off in the same conversation → MCP_UNAVAILABLE, native session kept, choice restored on reopen");
}

#[gpui_kit::test]
#[ignore = "requires isolated data and credentials for the read-only ZenTao connection"]
fn real_zentao_standalone_plugin_reads_by_id(cx: &mut TestAppContext) {
    use crate::{extensions::{Library, catalog}, task_sources as tasks};
    use dolina_plugin_api::{tasks::Kind, ui::Surface};

    cx.executor().allow_parking();
    let root = crate::extensions::root().canonicalize().unwrap();
    assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()) || root.starts_with("/private/tmp"));
    assert!(Library::load(&root).unwrap().mcp.is_empty());
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    let folder = std::path::PathBuf::from(std::env::var_os("DOLINA_TASK_QA_PACKAGE")
        .expect("set DOLINA_TASK_QA_PACKAGE to the reviewed Worker package"));
    let mut draft = catalog::plugin_source(folder.to_str().unwrap()).unwrap();
    catalog::prepare_worker_review(&root, &mut draft).unwrap();
    let consent = catalog::WorkerConsent { checked:[dolina_plugin_api::Capability::Network].into(), sidebar: ["zentao".into(), "pick".into()].into(), ..Default::default() };
    catalog::install_reviewed_worker(&root, draft, consent).unwrap();
    let picker = crate::plugins::worker::pages::composer_targets(&root, &project, &Default::default()).into_iter()
        .find(|target| target.view.surface == Surface::ComposerSource && target.view.id == "pick").unwrap();
    let source = picker.composer_task(&root).unwrap();
    assert!(picker.view.task_mcp.is_none());
    let connected = tasks::connect(&source, &project, tasks::Config {
        url: std::env::var("DOLINA_ZENTAO_QA_URL").unwrap(),
        account: std::env::var("DOLINA_ZENTAO_QA_ACCOUNT").unwrap(),
        ..Default::default()
    }, std::env::var("DOLINA_ZENTAO_QA_SECRET").unwrap(), true).expect("could not connect to ZenTao");
    let (backend, listed) = tasks::composer_list(&picker, &source, &project).expect("could not read real pending list");
    let tasks::ComposerBackend::Rest(revision) = &backend else { panic!("expected standalone connection"); };
    assert_eq!(&connected.revision, revision);
    println!("Production pending list: {} item(s)", listed.len());
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, &project);
    window.simulate_resize(gpui_kit::size(px(1360.), px(800.)));
    let wait_for = |window: &mut VisualTestContext, ready: &dyn Fn(&mut VisualTestContext) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            window.run_until_parked();
            if ready(window) { break; }
            assert!(Instant::now() < deadline, "禅道原生交互超时");
            std::thread::sleep(Duration::from_millis(12));
        }
    };
    let sidebar = "plugin-sidebar:example.zentao:zentao";
    let bug = std::env::var("DOLINA_ZENTAO_QA_BUG").unwrap();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click(sidebar, cx);
        window.render_frame(cx);
        assert_eq!(window.find("task-search").bounds().size.height, px(38.));
        window.click("task-search", cx);
        window.input(&bug, cx);
        window.press("enter", cx);
    });
    wait_for(&mut window, &|window| window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("task-lookup-error").is_none());
        window.try_find(("task-row", 0usize)).is_some_and(|row| row.visible())
    }));
    window.simulate_resize(gpui_kit::size(px(900.), px(650.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click(("task-row", 0usize), cx);
        window.render_frame(cx);
        assert!(window.find("task-back").visible(), "窄窗需要返回列表入口");
        window.click("task-back", cx);
        window.render_frame(cx);
        assert!(window.find(("task-row", 0usize)).visible());
        window.click("task-clear-search", cx);
        window.render_frame(cx);
        assert!(window.try_find("task-clear-search").is_none(), "回到待办必须清空编号");
        workspace.update(cx, |workspace, cx| workspace.close_plugin_page(window, cx));
    });
    window.simulate_resize(gpui_kit::size(px(1360.), px(800.)));
    let session = window.update(|window, cx| {
        window.render_frame(cx);
        window.click("attach", cx);
        window.render_frame(cx);
        window.click("composer-plugin-example.zentao-pick", cx);
        workspace.read(cx).focused_session(cx).unwrap()
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        let picker = window.find("composer-source-picker");
        assert!(picker.visible());
        assert_eq!(picker.bounds().size.width, px(540.));
        window.input(&format!("Bug {bug}"), cx);
        window.press("enter", cx);
    });
    wait_for(&mut window, &|window| window.update(|window, cx| {
        window.render_frame(cx);
        window.try_find(("composer-choice", 0usize)).is_some_and(|row| row.visible())
    }));
    window.update(|window, cx| {
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.find("composer-source-picker").visible(), "没有键盘选中的行时，回车不附加事项");
        window.press("down", cx);
        window.press("enter", cx);
    });
    wait_for(&mut window, &|window| window.update(|_, cx| session.read(cx).draft_attachments.iter()
        .any(|file| file.task_link().is_some_and(|link| link.task.id == bug && link.task.kind == Kind::Bug))));
    window.update(|window, cx| {
        cx.set_reduce_motion(true);
        window.hover(("attachment", 0usize), cx);
        window.render_frame(cx);
        let card = window.find(("attachment", 0usize)).bounds();
        let remove = window.find(("remove-attachment", 0usize)).bounds();
        assert_eq!(remove.size, gpui_kit::size(px(18.), px(18.)));
        assert!(remove.top() > card.top() && remove.right() < card.right());
        window.click(("remove-attachment", 0usize), cx);
        assert!(session.read(cx).draft_attachments.is_empty());
        assert!(!workspace.read(cx).plugin_surface.is_open());
        workspace.update(cx, |workspace, cx| workspace.split_focused(window, cx));
    });
    window.simulate_resize(gpui_kit::size(px(900.), px(650.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        let workspace = workspace.read(cx);
        let pane = workspace.panes[workspace.focused].entity_id().as_u64();
        let mut scope = window.within(("pane", pane));
        scope.click("attach", cx);
        scope.click("composer-plugin-example.zentao-pick", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        let workspace = workspace.read(cx);
        let pane = &workspace.panes[workspace.focused];
        let pane_width = pane.read(cx).width;
        let width = window.find("composer-source-picker").bounds().size.width;
        assert!(width < px(540.));
        assert!((f32::from(width) - (pane_width - 24.)).abs() <= 1.);
        window.press("escape", cx);
        assert!(window.try_find("composer-source-picker").is_none());
    });
    for (kind, input) in [(Kind::Bug, "BUG"), (Kind::Task, "TASK"), (Kind::Story, "STORY")] {
        let id = std::env::var(format!("DOLINA_ZENTAO_QA_{input}")).unwrap();
        let item = tasks::detail_by_id(&source, &project, revision, kind, &id).expect("could not read item by ID");
        assert_eq!(item.id, id);
        assert_eq!(item.kind, kind);
        assert!(!item.title.is_empty() && item.resolve.is_none());
        let attachments = tasks::composer_detail(&picker, &source, &project, &backend, &item, true).unwrap();
        assert_eq!(attachments[0].task_link().unwrap().task.id, id);
        println!("Read {} {} by ID ({})", kind.label(), id, item.status);
    }
    window.update(|_, cx| assert!(session.read(cx).items.is_empty(), "real business data must not be sent to an agent"));
    let other_project = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
    let other_source = crate::plugins::worker::pages::available(&root, Some(&other_project)).into_iter()
        .find(|target| target.view.surface == Surface::TaskSource).unwrap();
    assert_eq!(tasks::config(&other_source, &other_project).unwrap().revision, *revision);
    tasks::disconnect(&other_source, &other_project, revision).unwrap();
    assert!(tasks::config(&source, &project).is_none());
    let _ = std::fs::remove_dir(other_project);
    assert!(Library::load(&root).unwrap().mcp.is_empty());
}

#[gpui_kit::test]
#[ignore = "requires an isolated DOLINA_DATA_DIR"]
fn m4_recall_opens_citations_and_demotes_incorrect_memory(cx: &mut TestAppContext) {
    use crate::extensions::{self, knowledge};
    use agent_core::Record;
    use serde_json::json;
    let root = extensions::root().canonicalize().unwrap();
    assert!(root.to_string_lossy().contains("/pg-m4-"));
    let project = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(folder.path().join("docs")).unwrap();
    std::fs::write(folder.path().join("docs/checklist.md"), "# Checklist\nDolina native acceptance.").unwrap();
    let web = std::env::var("DOLINA_M4_WEB_SOURCE").ok();
    let base = web.as_ref().map_or_else(
        || json!({"id":"checklist","name":"验收清单","path":"docs"}),
        |url| json!({"id":"checklist","name":"验收清单","url":url}),
    );
    std::fs::write(folder.path().join("dolina-plugin.json"), json!({
        "manifestVersion":1, "id":"acceptance.docs", "name":"验收资料", "version":"1.0.0",
        "api":"^1.2", "execution":"declarative", "engines":{"dolina":">=0.1.0"},
        "contributes":{"knowledgeBases":[base]}
    }).to_string()).unwrap();
    let draft = extensions::catalog::read_plugin(folder.path()).unwrap();
    extensions::catalog::install_plugin(&root, draft).unwrap();
    let query = if web.is_some() { "Example Domain" } else { "acceptance" };
    let hits = knowledge::search(&root, Some(project.path()), query, None, None).unwrap();
    assert_eq!(hits.len(), 1);
    let expected = knowledge::citation_url(&root, project.path(), &hits[0], &Default::default()).unwrap();
    if let Some(url) = web { assert_eq!(expected, url); }
    use extensions::memory;
    let rule = memory::Input { text: Some("发布前必须核对回滚方案".into()), kind: Some("rule".into()), ..Default::default() };
    memory::save(&root, rule, memory::FROM_USER, None).unwrap();
    let caller = memory::Caller { project: Some(project.path().to_owned()), agent: None };
    let found = memory::search(&root, &memory::Query { text: "回滚方案".into(), scopes: caller.scopes("all").unwrap(), ..Default::default() }).unwrap();
    assert_eq!(found.len(), 1);
    let answer = found.iter().map(|hit| memory::line(&hit.memory, &caller)).collect::<Vec<_>>().join("\n");
    let real = std::env::var_os("DOLINA_M4_REAL_CODEX").is_some();
    palette_host(cx);
    if real {
        cx.executor().allow_parking();
        let home = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap()).canonicalize().unwrap();
        assert!(home.to_string_lossy().contains("/pg-m4-"));
        cx.update(|cx| cx.global_mut::<AgentHost>().replace(AgentKind::Codex, AgentRuntime::probe(AgentKind::Codex)));
    }
    let (mut window, workspace) = fixture_window(cx, project.path());
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let incoming = |frame| Record::In { at: agent_core::now_ms(), frame };
    let output = |id, name, result: String| [
        incoming(json!({"type":"tool_execution_start","toolCallId":id,"toolName":name,"args":{}})),
        incoming(json!({"type":"tool_execution_end","toolCallId":id,"toolName":name,"result":{"content":[{"type":"text","text":result}],"details":{}},"isError":false})),
    ];
    let prompt = "检查上线清单";
    let mut records = vec![
        Record::Out { at: agent_core::now_ms(), frame: json!({"type":"prompt","message":prompt}) },
        incoming(json!({"type":"agent_start"})),
        incoming(json!({"type":"message_start","message":{"role":"user","content":prompt}})),
    ];
    records.extend(output("memory", "mcp__dolina_memory__memory_search", answer));
    records.extend(output("kb", "mcp__dolina_knowledge__knowledge_search", serde_json::to_string(&hits).unwrap()));
    for n in 0..94 {
        let id = format!("tool-{n}");
        records.push(incoming(json!({"type":"tool_execution_start","toolCallId":id,"toolName":"read","args":{"path":"test.txt"}})));
        records.push(incoming(json!({"type":"tool_execution_end","toolCallId":id,"result":{"content":[],"details":{}},"isError":false})));
    }
    records.push(incoming(json!({"type":"message_start","message":{"role":"assistant","content":[]}})));
    records.push(incoming(json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"已检查。"}],"stopReason":"stop"}})));
    records.push(incoming(json!({"type":"agent_end","messages":[]})));
    records.push(incoming(json!({"type":"agent_settled","aborted":false})));
    if real {
        window.update(|window, cx| {
            session.update(cx, |state, cx| {
                if state.agent != AgentKind::Codex { state.pick_agent(AgentKind::Codex, cx).unwrap(); }
                state.set_approval(PermissionMode::ReadOnly, cx);
            });
            let pane = workspace.read(cx).panes[workspace.read(cx).focused].clone();
            pane.update(cx, |pane, cx| pane.focus_input(window, cx));
            window.input(&format!("验收检索。请在本轮分别调用 dolina-memory 的 memory_search，用「回滚方案」为 query，以及 dolina-knowledge 的 knowledge_search，用「{query}」为 query。两次都实际调用，之后简短复述检索结果。"), cx);
            window.press("enter", cx);
        });
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            window.executor().advance_clock(Duration::from_millis(32));
            window.run_until_parked();
            let done = window.update(|_, cx| {
                let state = session.read(cx);
                state.status() == Status::Idle && state.items.iter().any(|item| matches!(item.kind, ItemKind::Assistant { streaming: false, .. }))
            });
            if done { break; }
            assert!(Instant::now() < deadline, "Codex did not finish the recall turn");
            std::thread::sleep(Duration::from_millis(12));
        }
    }
    let user = window.update(|_, cx| session.update(cx, |state, cx| {
        if !real {
            assert_eq!(state.agent, AgentKind::Pi);
            state.apply_records_for_test(&records, false, cx);
        }
        assert_eq!(state.status(), Status::Idle);
        state.items.iter().find(|item| matches!(item.kind, ItemKind::User { .. })).unwrap().id
    }));
    window.simulate_resize(gpui_kit::size(px(900.), px(700.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        cx.set_reduce_motion(true);
        assert!(window.try_find(("recall-toggle", user)).is_none());
        window.click(("turn-detail", user), cx);
        window.render_frame(cx);
        assert!(window.find(("turn-detail", user)).visible());
        let panel = window.find(("turn-stats", user)).bounds();
        assert!(panel.size.height <= px(132.));
        if !real {
            assert_eq!(panel.size.height, px(132.));
            let header = window.find(("turn-detail", user)).bounds();
            let recall = window.find(("recall-toggle", user)).bounds();
            let initial = window.find(("scroll-content", user)).bounds();
            window.scroll(("turn-stats", user), gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-120.))), cx);
            window.render_frame(cx);
            window.render_frame(cx);
            let scrolled = window.find(("scroll-content", user)).bounds();
            assert_eq!(window.find(("turn-stats", user)).bounds(), panel);
            assert_eq!(window.find(("turn-detail", user)).bounds(), header);
            assert_eq!(window.find(("recall-toggle", user)).bounds().top() - recall.top(), scrolled.top() - initial.top());
            assert!(scrolled.top() < initial.top(), "expected inner scroll, panel={panel:?} content={initial:?} after={scrolled:?}");
            window.scroll(("turn-stats", user), gpui_kit::ScrollDelta::Lines(gpui_kit::point(0., -250.)), cx);
            window.render_frame(cx);
            let end = window.find(("scroll-content", user)).bounds();
            assert!(end.bottom() <= panel.bottom() + px(1.), "last tool must be visible, {end:?} vs {panel:?}");
            window.scroll(("turn-stats", user), gpui_kit::ScrollDelta::Lines(gpui_kit::point(0., 250.)), cx);
            window.render_frame(cx);
            assert_eq!(window.find(("scroll-content", user)).bounds(), initial);
            assert_eq!(window.find(("turn-stats", user)).bounds(), panel);
            let thumb_x = panel.right() - px(4.);
            window.drag(gpui_kit::point(thumb_x, panel.top() + px(8.)),
                gpui_kit::point(thumb_x, panel.bottom() - px(2.)), cx);
            window.render_frame(cx);
            assert!(window.find(("scroll-content", user)).bounds().top() < initial.top());
            window.click(("turn-stats", user), cx);
            window.press("home", cx);
            assert_eq!(window.find(("scroll-content", user)).bounds(), initial);
            window.press("pagedown", cx);
            assert!(window.find(("scroll-content", user)).bounds().top() < initial.top());
            window.press("home", cx);
            assert_eq!(window.find(("turn-detail", user)).bounds(), header);
        }
        assert!(window.find(("recall-toggle", user)).visible());
        assert!(window.try_find(("recall-open-source", 0usize)).is_none());
        window.click(("recall-toggle", user), cx);
        window.render_frame(cx);
        let expanded = window.find(("turn-stats", user)).bounds();
        assert!(expanded.size.height <= px(132.));
        for id in [("recall-open-source", 0usize), ("recall-flag", 0usize)] {
            let dy = expanded.center().y - window.find(id).bounds().center().y;
            window.scroll(("turn-stats", user), gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), dy)), cx);
            window.render_frame(cx);
            assert!(expanded.contains(&window.find(id).bounds().center()));
            window.click(id, cx);
        }
        window.render_frame(cx);
        assert!(window.try_find(("recall-flag", 0usize)).is_none());
    });
    assert_eq!(cx.opened_url().as_deref(), Some(expected.as_str()));
    if !real {
        window.simulate_resize(gpui_kit::size(px(620.), px(560.)));
        window.update(|window, cx| {
            window.render_frame(cx);
            let header = window.find(("turn-detail", user)).bounds();
            let panel = window.find(("turn-stats", user)).bounds();
            assert_eq!(panel.size.height, px(132.));
            window.scroll(("turn-stats", user), gpui_kit::ScrollDelta::Lines(gpui_kit::point(0., -250.)), cx);
            window.render_frame(cx);
            assert_eq!(window.find(("turn-detail", user)).bounds(), header);
            assert!(window.find(("scroll-content", user)).bounds().bottom() <= panel.bottom() + px(1.));
            window.click(("turn-detail", user), cx);
            window.render_frame(cx);
            assert!(window.try_find(("turn-stats", user)).is_none());
        });
    }
    let saved = memory::memories(&root).unwrap();
    assert_eq!(saved[0].status, memory::MemoryStatus::Candidate);
    assert!(saved[0].recall_feedback.is_some());
    let again = memory::Query { text: "回滚方案".into(), scopes: caller.scopes("all").unwrap(), ..Default::default() };
    assert!(memory::search(&root, &again).unwrap().is_empty());
    assert!(memory::digest(&root, Some(project.path()), None).unwrap().is_none());
    if real { window.update(|_, cx| session.update(cx, |state, cx| state.release_if_idle(cx))); }
}

#[gpui_kit::test]
#[ignore = "requires an isolated saved ZenTao proposal with a matching Worker connection"]
fn saved_writeback_card_keeps_its_position_when_switching_actions(cx: &mut TestAppContext) {
    let root = crate::extensions::root().canonicalize().unwrap();
    assert!(root.parent().unwrap().file_name().unwrap().to_string_lossy().starts_with("pg-layout-"));
    let record = store::conversation_store().list().unwrap().conversations.into_iter()
        .find(|meta| root.join("conversations").join(meta.id.to_string()).join("task-card.json").is_file()).unwrap();
    let summary = SessionSummary::from_record(record);
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, &summary.cwd);
    window.update(|window, cx| workspace.update(cx, |w, cx| w.open_stored(&summary, window, cx)));
    window.run_until_parked();
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let (resolutions, builds, initial_build) = window.update(|_, cx| {
        let state = session.read(cx);
        let card = state.task_card.as_ref().unwrap();
        let target = crate::task_sources::target_for(state.project(), &card.link)
            .expect("the layout fixture needs the Worker connection for this revision");
        let resolutions = crate::task_sources::resolve_options(&target).unwrap().choices.clone();
        let builds = card.link.task.resolve.as_ref().map(|r| r.builds.clone()).unwrap_or_default();
        (resolutions, builds, card.build.clone())
    });
    let mut actions = vec![("operation:resolve", None), ("resolution", Some("duplicate")), ("resolution", Some("fixed"))];
    if let Some((alt, _)) = builds.iter().find(|(id, _)| id != &initial_build) {
        actions.extend([("build", Some(alt.as_str())), ("build", Some(initial_build.as_str()))]);
    }
    actions.push(("operation:comment", None));
    for (width, height) in [(1360., 850.), (900., 700.)] {
        window.simulate_resize(gpui_kit::size(px(width), px(height)));
        window.run_until_parked();
        let bounds = |window: &gpui_kit::Window| {
            ["plugin-task-card", "operation:comment", "operation:resolve", "write"].map(|id| window.find(id).bounds())
        };
        let before = window.update(|window, cx| {
            window.render_frame(cx);
            bounds(window)
        });
        for &(key, selection) in &actions {
            window.update(|window, cx| window.click(key, cx));
            if let Some(value) = selection {
                let choices = if key == "resolution" { &resolutions } else { &builds };
                let index = choices.iter().position(|(id, _)| id == value).unwrap();
                window.run_until_parked();
                window.update(|window, cx| {
                    window.render_frame(cx);
                    assert!(window.find("popup-menu").visible());
                    for _ in 0..=index { window.press("down", cx); }
                    window.press("enter", cx);
                });
            }
            window.run_until_parked();
            window.update(|window, cx| {
                window.render_frame(cx);
                let card = session.read(cx).task_card.as_ref().unwrap();
                assert_eq!(card.operation.id(), key.strip_prefix("operation:").unwrap_or("resolve"));
                assert_eq!(card.decision, crate::task_sources::Decision::Ask);
                if let Some(value) = selection {
                    assert_eq!(if key == "resolution" { &card.resolution } else { &card.build }, value);
                }
                assert_eq!(bounds(window), before, "{width}×{height} after {key} {selection:?}");
            });
        }
    }
}

#[gpui_kit::test]
#[ignore = "requires an isolated Codex home, a real model and the loopback ZenTao fixture"]
fn real_codex_proposes_writeback_after_verification(cx: &mut TestAppContext) {
    use crate::{extensions::catalog, task_sources as tasks};
    cx.executor().allow_parking();
    let root = crate::extensions::root().canonicalize().unwrap();
    let home = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap()).canonicalize().unwrap();
    let fixture = home.parent().unwrap();
    assert!(fixture.starts_with("/private/tmp") && root == fixture.join("data"));
    assert!(store::conversation_store().list().unwrap().conversations.is_empty());
    let project = fixture.join("project").canonicalize().unwrap();
    let live_id = std::env::var("DOLINA_WRITEBACK_LIVE_BUG").ok();
    let bug = live_id.as_deref().unwrap_or("4812");
    let (url, account, secret) = if live_id.is_some() {
        (std::env::var("DOLINA_ZENTAO_QA_URL").unwrap(),std::env::var("DOLINA_ZENTAO_QA_ACCOUNT").unwrap(),std::env::var("DOLINA_ZENTAO_QA_SECRET").unwrap())
    } else {
        let port: u16 = std::env::var("DOLINA_WRITEBACK_TEST_PORT").unwrap().parse().unwrap();
        (format!("http://127.0.0.1:{port}"), "qa".into(), "qa-secret".into())
    };
    let plugin = std::path::PathBuf::from(std::env::var_os("DOLINA_TASK_QA_PACKAGE")
        .expect("set DOLINA_TASK_QA_PACKAGE to the reviewed Worker package"));
    let mut draft = catalog::plugin_source(plugin.to_str().unwrap()).unwrap();
    catalog::prepare_worker_review(&root, &mut draft).unwrap();
    catalog::install_reviewed_worker(&root, draft, catalog::WorkerConsent { checked:[dolina_plugin_api::Capability::Network].into(), sidebar: ["zentao".into()].into(), ..Default::default() }).unwrap();
    let target = {
        let target = crate::plugins::worker::pages::available(&root, Some(&project)).into_iter().find(|target| target.view.id == "zentao").unwrap();
        let cache = tasks::connect(&target, &project, tasks::Config { url, account, write_id:live_id.clone().unwrap_or_default(), allow_write: true, ..Default::default() }, secret, true).unwrap();
        if live_id.is_some() {
            assert!(cache.tasks.iter().any(|task| task.id == bug && task.title.starts_with("【Dolina 插件验收专用】")));
        }
        target
    };
    palette_host(cx);
    cx.update(|cx| cx.global_mut::<AgentHost>().replace(AgentKind::Codex, AgentRuntime::probe(AgentKind::Codex)));
    let (mut window, workspace) = fixture_window(cx, &project);
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    window.update(|_, cx| session.update(cx, |state, cx| {
        if state.agent != AgentKind::Codex { state.pick_agent(AgentKind::Codex, cx).unwrap(); }
        state.set_approval(PermissionMode::ReadOnly, cx);
    }));
    for (turn, prompt) in ["只用 get_task 看看禅道 Bug 4812，告诉我标题。", "验收任务是核对刚才读取的标题。核对已完成，请用 dolina-zentao 的 propose_writeback 对 4812 提议加备注，说明标题核对结果，然后用一句话回答。"].into_iter().enumerate() {
        let prompt = prompt.replace("4812", bug);
        window.update(|window, cx| {
            let pane = workspace.read(cx).panes[workspace.read(cx).focused].clone();
            pane.update(cx, |pane, cx| pane.focus_input(window, cx));
            window.input(&prompt, cx);
            window.press("enter", cx);
        });
        let deadline = Instant::now() + Duration::from_secs(150);
        loop {
            window.executor().advance_clock(Duration::from_millis(32));
            window.run_until_parked();
            let done = window.update(|_, cx| {
                let state = session.read(cx);
                if let Some(crate::session::Pending::Approval { item_id, tool }) = state.pending() {
                    assert!(tool.input["server"] == "dolina-zentao" || tool.name.contains("dolina-zentao"));
                    session.update(cx, |s, cx| s.answer_approval(item_id, agent_core::ApprovalChoice::Allow, None, "QA".into(), cx));
                    return false;
                }
                state.status() == Status::Idle && state.items.iter().filter(|item| matches!(item.kind, ItemKind::User { .. })).count() == turn + 1 &&
                    matches!(state.items.last().map(|item| &item.kind), Some(ItemKind::Assistant { streaming: false, .. }))
            });
            if done { break; }
            assert!(Instant::now() < deadline, "model did not finish turn {turn}");
            std::thread::sleep(Duration::from_millis(12));
        }
        window.update(|window, cx| {
            window.render_frame(cx);
            assert_eq!(session.read(cx).task_card.is_some(), turn == 1);
            if turn == 1 {
                let card = session.read(cx).task_card.as_ref().unwrap();
                assert_eq!(card.operation, tasks::Operation::Comment);
                assert_eq!(card.link.task.id, bug);
                assert!(window.find("plugin-task-card").visible());
                window.click("write", cx);
            }
        });
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        window.run_until_parked();
        if window.update(|_, cx| session.read(cx).task_card.as_ref().unwrap().decision == tasks::Decision::Done) { break; }
        assert!(Instant::now() < deadline, "confirmed write never finished");
        std::thread::sleep(Duration::from_millis(12));
    }
    window.update(|_, cx| session.update(cx, |session, cx| session.release_if_idle(cx)));
    let cfg = tasks::config(&target, &project).unwrap();
    let task = tasks::detail_by_id(&target, &project, &cfg.revision, dolina_plugin_api::tasks::Kind::Bug, bug).unwrap();
    assert_eq!(task.status, "激活");
    assert!(task.history.iter().any(|entry| entry.contains("comment")));
}

#[gpui_kit::test]
#[ignore = "requires an isolated Codex home with a real model and a probe MCP, read-only ZenTao credentials and the Dolina executable"]
fn real_codex_zentao_tool_turn_detail_and_conversation_mcp_off(cx: &mut TestAppContext) {
    use crate::{extensions::{Library, catalog}, session::{Pending, TurnTail}, task_sources as tasks};
    use agent_core::ApprovalChoice;
    use dolina_plugin_api::ui::Surface;
    use std::fs;

    cx.executor().allow_parking();
    let root = crate::extensions::root().canonicalize().unwrap();
    let codex = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap()).canonicalize().unwrap();
    let fixture = codex.parent().unwrap().to_owned();
    assert!(fixture.starts_with("/private/tmp"));
    assert!(root.starts_with(&fixture), "data must be isolated");
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    assert!(store::conversation_store().list().unwrap().conversations.is_empty());
    let probe_log = codex.join("probe.log");
    let probe_starts = || fs::read_to_string(&probe_log).map_or(0, |text| text.lines().count());
    let project = fixture.join("project");
    fs::create_dir_all(&project).unwrap();
    let project = project.canonicalize().unwrap();

    let folder = std::path::PathBuf::from(std::env::var_os("DOLINA_TASK_QA_PACKAGE")
        .expect("set DOLINA_TASK_QA_PACKAGE to the reviewed Worker package"));
    let mut draft = catalog::plugin_source(folder.to_str().unwrap()).unwrap();
    catalog::prepare_worker_review(&root, &mut draft).unwrap();
    let consent = catalog::WorkerConsent { checked:[dolina_plugin_api::Capability::Network].into(), sidebar: ["zentao".into(), "pick".into()].into(), ..Default::default() };
    catalog::install_reviewed_worker(&root, draft, consent).unwrap();
    let source = crate::plugins::worker::pages::available(&root, Some(&project)).into_iter()
        .find(|target| target.view.surface == Surface::TaskSource).unwrap();
    tasks::connect(&source, &project, tasks::Config {
        url: std::env::var("DOLINA_ZENTAO_QA_URL").unwrap(),
        account: std::env::var("DOLINA_ZENTAO_QA_ACCOUNT").unwrap(),
        ..Default::default()
    }, std::env::var("DOLINA_ZENTAO_QA_SECRET").unwrap(), true).expect("could not connect to ZenTao");
    let servers = tasks::agent_sources(&root, &project).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    assert_eq!(servers, ["dolina-zentao"]);
    assert!(Library::load(&root).unwrap().mcp.is_empty());
    let bug = std::env::var("DOLINA_ZENTAO_QA_BUG").unwrap();

    palette_host(cx);
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(AgentKind::Codex);
        assert_eq!(runtime.status, AgentStatus::Ready, "{:?}", runtime.error);
        cx.global_mut::<AgentHost>().replace(AgentKind::Codex, runtime);
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    window.simulate_resize(gpui_kit::size(px(1200.), px(800.)));
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    window.update(|window, cx| {
        session.update(cx, |s, cx| {
            if s.agent != AgentKind::Codex { s.pick_agent(AgentKind::Codex, cx).unwrap(); }
            s.set_approval(PermissionMode::ReadOnly, cx);
        });
        window.input(&format!("Use the get_task tool of the dolina-zentao MCP server to read Bug {bug} exactly once. Then reply with one short sentence: its title and status. Do not run shell commands or read files."), cx);
        window.press("enter", cx);
    });
    let mut live_labels = Vec::new();
    let run = |window: &mut VisualTestContext, live_labels: &mut Vec<String>, expected_replies: usize| {
        let deadline = Instant::now() + Duration::from_secs(150);
        loop {
            window.executor().advance_clock(Duration::from_millis(32));
            window.run_until_parked();
            let done = window.update(|window, cx| {
                window.render_frame(cx);
                let state = session.read(cx);
                if let Some(TurnTail::Live { label, .. }) = state.items.len().checked_sub(1).and_then(|last| state.turn_tail(last)) {
                    if live_labels.last() != Some(&label) { live_labels.push(label); }
                }
                if let Some(Pending::Approval { item_id, tool }) = state.pending() {
                    assert!(tool.name.contains("get_task") || tool.name.contains("find_task") || tool.name.contains("dolina-zentao"),
                        "unexpected approval: {} {}", tool.name, tool.input);
                    session.update(cx, |s, cx| assert!(s.answer_approval(item_id, ApprovalChoice::Allow, None, "read-only ZenTao QA".into(), cx)));
                    return false;
                }
                for item in &state.items {
                    if let ItemKind::Notice { level: agent_core::Level::Error, text } = &item.kind { panic!("{text}"); }
                }
                state.status() == Status::Idle && state.items.iter().filter(|item| matches!(&item.kind,
                    ItemKind::User { .. })).count() == expected_replies
                    && matches!(state.items.last().map(|item| &item.kind), Some(ItemKind::Assistant { streaming: false, .. }))
            });
            if done { break; }
            assert!(Instant::now() < deadline, "Codex turn timed out; seen {live_labels:?}");
            std::thread::sleep(Duration::from_millis(12));
        }
    };
    run(&mut window, &mut live_labels, 1);
    assert!(live_labels.iter().any(|label| label.starts_with("正在启动") || label == "等待模型回复"), "{live_labels:?}");
    let first_probe = probe_starts();
    assert!(first_probe >= 1, "Codex's own MCP starts while it is on");
    let user = window.update(|window, cx| {
        let state = session.read(cx);
        let call = state.items.iter().find_map(|item| match &item.kind {
            ItemKind::Tool(tool) if tool.input["server"] == "dolina-zentao" => Some(tool.clone()),
            _ => None,
        }).expect("Codex must call the ZenTao tool");
        assert_eq!(call.status, agent_core::ToolStatus::Done, "{}", call.output);
        assert!(call.output.contains(&bug), "{}", call.output);
        let title = crate::timeline::tool_activity(&call);
        assert!(title.contains("禅道 · 读取 Bug"), "{title}");
        let last = state.items.len() - 1;
        let Some(TurnTail::Done(detail)) = state.turn_tail(last) else { panic!("finished turn needs its detail line") };
        assert!(detail.tools.iter().any(|tool| tool.title == title));
        assert!(detail.summary.first_token.is_some() && detail.summary.total > Duration::ZERO);
        assert!(!detail.open);
        let user = detail.user;
        window.render_frame(cx);
        assert!(window.find(("turn-detail", user)).visible());
        println!("Turn 1: {:?} · tools {:?} · live {live_labels:?}", detail.summary.total,
            detail.tools.iter().map(|tool| &tool.title).collect::<Vec<_>>());
        cx.set_reduce_motion(true);
        window.click(("turn-detail", user), cx);
        window.render_frame(cx);
        let Some(TurnTail::Done(detail)) = session.read(cx).turn_tail(last) else { unreachable!() };
        assert!(detail.open);
        user
    });

    let id = window.update(|window, cx| {
        let id = session.read(cx).conversation_id().unwrap();
        session.update(cx, |state, cx| {
            state.extension_overrides.mcp_off.insert("dolina-zentao".into());
            state.extension_overrides.mcp_off.insert("probe".into());
            cx.notify();
        });
        let pane = workspace.read(cx).panes[workspace.read(cx).focused].clone();
        pane.update(cx, |pane, cx| pane.focus_input(window, cx));
        window.render_frame(cx);
        window.input("Are any tools from the dolina-zentao or probe MCP servers available to you right now? Do not call any tool. Reply only TOOLS_AVAILABLE or TOOLS_UNAVAILABLE.", cx);
        window.press("enter", cx);
        id
    });
    let resumed_probe = first_probe;
    live_labels.clear();
    run(&mut window, &mut live_labels, 2);
    window.update(|_, cx| {
        let state = session.read(cx);
        let reply = state.items.iter().rev().find_map(|item| match &item.kind {
            ItemKind::Assistant { text, .. } => Some(text.trim().trim_matches('`').to_owned()),
            _ => None,
        }).unwrap();
        assert_eq!(reply, "TOOLS_UNAVAILABLE");
        let Some(TurnTail::Done(detail)) = state.turn_tail(state.items.len() - 1) else { panic!("second turn detail") };
        assert!(detail.tools.is_empty() && detail.user != user);
        let Some(TurnTail::Done(first)) = state.turn_tail(state.index_of(detail.user).unwrap() - 1) else { panic!("first turn keeps its line") };
        assert_eq!(first.user, user);
    });
    assert_eq!(probe_starts(), resumed_probe, "the disabled Codex MCP must not start again");
    let stages = agent_core::StageLog::read_stages(&store::conversation_store().stages(id));
    assert_eq!(stages.len(), 2, "turning tools off restarts the Agent");
    assert!(stages[1].iter().any(|record| matches!(record, agent_core::Record::Launch { resume: Some(_), .. })),
        "the second stage resumes the same Codex thread");
    println!("Turn 2: tools off, resumed natively, probe starts stayed at {resumed_probe}, live {live_labels:?}");
    window.update(|_, cx| session.update(cx, |session, cx| session.release_if_idle(cx)));
    tasks::disconnect(&source, &project, &tasks::config(&source, &project).unwrap().revision).unwrap();
}

#[gpui_kit::test]
#[ignore = "requires isolated Pi credentials, real Node and a local ZenTao fixture"]
fn real_pi_reads_image_from_zentao_composer_source(cx: &mut TestAppContext) {
    use crate::{extensions::{Library, catalog}, task_sources as tasks};
    use dolina_plugin_api::ui::Surface;

    cx.executor().allow_parking();
    let root = PathBuf::from(std::env::var_os("DOLINA_COMPOSER_PI_QA").unwrap()).canonicalize().unwrap();
    assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()) || root.starts_with("/private/tmp"));
    let project = root.join("project").canonicalize().unwrap();
    let data = crate::extensions::root().canonicalize().unwrap();
    assert_eq!(data, root.join("data"));
    for key in ["PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
        let path = PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap();
        assert!(path.starts_with(&root));
    }
    assert!(std::env::var_os("DOLINA_NO_KEYCHAIN").is_some());
    assert!(store::conversation_store().list().unwrap().conversations.is_empty());
    let port: u16 = std::env::var("DOLINA_COMPOSER_ZENTAO_MOCK_PORT").unwrap().parse().unwrap();
    let plugin = std::path::PathBuf::from(std::env::var_os("DOLINA_TASK_QA_PACKAGE")
        .expect("set DOLINA_TASK_QA_PACKAGE to the reviewed Worker package"));
    let mut draft = catalog::plugin_source(plugin.to_str().unwrap()).unwrap();
    catalog::prepare_worker_review(&data, &mut draft).unwrap();
    let consent = catalog::WorkerConsent { checked:[dolina_plugin_api::Capability::Network].into(), sidebar: ["zentao".into(), "pick".into()].into(), ..Default::default() };
    catalog::install_reviewed_worker(&data, draft, consent).unwrap();
    Library::update(&data, |library| { library.memory = false; Ok(()) }).unwrap();
    let target = crate::plugins::worker::pages::available(&data, Some(&project)).into_iter()
        .find(|target| target.view.surface == Surface::TaskSource).unwrap();
    let cache = tasks::connect(&target, &project, tasks::Config {
        url: format!("http://127.0.0.1:{port}"), account: "qa".into(),
        ..Default::default()
    }, "qa-secret".into(), true).unwrap();
    assert_eq!(cache.tasks.len(), 4);
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let mut host = AgentHost::fixture();
        let runtime = AgentRuntime::probe(AgentKind::Pi);
        assert_eq!(runtime.status, AgentStatus::Ready, "Pi: {:?}", runtime.error);
        let model = runtime.default_model.as_ref().unwrap();
        println!("Pi model: {}/{}", model.provider, model.id);
        host.replace(AgentKind::Pi, runtime);
        cx.set_global(host);
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    window.simulate_resize(gpui_kit::size(px(1280.), px(760.)));
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |state, cx| {
            if state.agent != AgentKind::Pi { state.pick_agent(AgentKind::Pi, cx).unwrap(); }
            state.set_approval(PermissionMode::ReadOnly, cx);
        });
        window.render_frame(cx);
        window.click("attach", cx);
        window.render_frame(cx);
        window.click("composer-plugin-example.zentao-pick", cx);
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("composer-source-picker").visible());
        window.press("enter", cx);
        assert!(window.find("composer-source-picker").visible());
        window.input("4812", cx);
        window.press("enter", cx);
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        window.run_until_parked();
        let visible = window.update(|window, cx| {
            window.render_frame(cx);
            window.try_find(("composer-choice", 0usize)).is_some_and(|row| row.visible())
        });
        if visible { break; }
        assert!(Instant::now() < deadline, "ZenTao picker did not show the fixture bug");
        std::thread::sleep(Duration::from_millis(12));
    }
    window.update(|window, cx| { window.press("down", cx); window.press("enter", cx); });
    let deadline = Instant::now() + Duration::from_secs(27);
    loop {
        window.run_until_parked();
        let ready = window.update(|_, cx| {
            let state = session.read(cx);
            assert!(state.items.is_empty(), "picking a work item must not send");
            state.draft_attachments.len() == 2
        });
        if ready { break; }
        assert!(Instant::now() < deadline, "ZenTao picker did not attach its task and PNG");
        std::thread::sleep(Duration::from_millis(12));
    }
    window.update(|window, cx| {
        let state = session.read(cx);
        let link = state.draft_attachments.iter().find_map(crate::attachments::Attachment::task_link).unwrap();
        assert_eq!(link.task.id, "4812");
        assert!(link.task.resolve.is_none());
        assert_eq!(state.draft_attachments.iter().filter(|file| file.kind() == crate::attachments::Kind::Image).count(), 1);
        window.input("Look at the attached picture. Reply with only the four digits drawn in the image. Do not call any tools or infer the code from the item title.", cx);
        window.press("enter", cx);
    });
    wait_real(&mut window, &session, "7391", 1);
    window.update(|_, cx| {
        let state = session.read(cx);
        assert!(state.task_card.is_none(), "the composer source must not offer write-back");
        let id = state.conversation_id().unwrap();
        let png_count = agent_core::StageLog::read_stages(&store::conversation_store().stages(id)).iter().flatten()
            .filter_map(|record| match record {
                agent_core::Record::Out { frame, .. } if frame["type"] == "prompt" => frame["images"].as_array(),
                _ => None,
            }).flatten().filter(|image| image["mimeType"] == "image/png").count();
        assert_eq!(png_count, 1);
        session.update(cx, |state, cx| state.release_if_idle(cx));
    });
    println!("ZenTao picker attached Bug 4812 and one PNG without sending. Pi read the image as 7391 after manual send; no write-back card.");
}

/// The upstream package, real Pi RPC, a configured real provider and both
/// packaged stdio processes. Only the known calculator call is approved.
#[gpui_kit::test]
#[ignore = "requires an isolated Pi home with a real model and the packaged Dolina executable"]
fn real_pi_calls_magpie_calc(cx: &mut TestAppContext) {
    use crate::extensions::{Library, PluginScope, catalog};
    use crate::session::Pending;
    use agent_core::{ApprovalChoice, ToolStatus};
    use serde_json::Value;

    const TOOL: &str = "mcp__pg_magpie_calc__eval";
    const EXPR: &str = "(2^127+17)/97";
    const EXPECTED: &str = "170141183460469231731687303715884105745/97";
    cx.executor().allow_parking();
    let project = PathBuf::from(std::env::var_os("DOLINA_MAGPIE_PI_QA").unwrap()).canonicalize().unwrap();
    let data = crate::extensions::root().canonicalize().unwrap();
    let fixture = project.parent().unwrap();
    assert!(fixture.starts_with(std::env::temp_dir().canonicalize().unwrap()) || fixture.starts_with("/private/tmp"));
    assert!(data.starts_with(fixture));
    for key in ["PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
        let path = PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap();
        assert!(path.starts_with(fixture));
    }
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    assert!(store::conversation_store().list().unwrap().conversations.is_empty());
    let draft = catalog::plugin_source("npm:@magpie-community/tools-calc@0.1.0").unwrap();
    assert_eq!(draft.plugin.id, "magpie-calc");
    assert_eq!(draft.mcp[0].allowed.as_deref().unwrap(), ["eval", "convert"]);
    catalog::install_plugin(&data, draft).unwrap();
    Library::update(&data, |state| {
        state.memory = false;
        state.plugins[0].scope = PluginScope::Project { root: project.clone() };
        Ok(())
    }).unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let mut host = AgentHost::fixture();
        let runtime = AgentRuntime::probe(AgentKind::Pi);
        assert_eq!(runtime.status, AgentStatus::Ready, "Pi is not ready: {:?}", runtime.error);
        if let Some(model) = &runtime.default_model { println!("Pi model: {}/{}", model.provider, model.id); }
        host.replace(AgentKind::Pi, runtime);
        cx.set_global(host);
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |s, cx| {
            if s.agent != AgentKind::Pi { s.pick_agent(AgentKind::Pi, cx).unwrap(); }
            s.set_approval(PermissionMode::Ask, cx);
        });
        window.render_frame(cx);
        window.input(&format!(
            "Call the actual {TOOL} tool once with exactly this expression: {EXPR}. Do not use shell, code mode, other tools or mental math. When it returns, reply with only the exact fraction string from the tool."
        ), cx);
        window.press("enter", cx);
        session
    });
    let start = Instant::now();
    let mut approved = false;
    while start.elapsed() < Duration::from_secs(100) {
        window.executor().advance_clock(Duration::from_millis(32));
        window.run_until_parked();
        let complete = window.update(|_, cx| {
            let s = session.read(cx);
            if let Some(Pending::Approval { item_id, tool }) = s.pending() {
                assert!(!approved, "unexpected additional approval: {}", tool.name);
                assert_eq!(tool.name, TOOL, "refusing to approve an unrelated Pi tool");
                assert_eq!(tool.input["expression"], EXPR);
                session.update(cx, |s, cx| {
                    assert!(s.answer_approval(item_id, ApprovalChoice::Allow, None, "Approved calculator test only".into(), cx));
                });
                approved = true;
                return false;
            }
            for item in &s.items {
                if let ItemKind::Notice { level: agent_core::Level::Error, text } = &item.kind {
                    panic!("real Pi failed: {text}");
                }
            }
            let executed = s.items.iter().any(|item| matches!(&item.kind, ItemKind::Tool(tool)
                if tool.name == TOOL && tool.status == ToolStatus::Done && tool.output.contains(EXPECTED)));
            let answered = s.items.iter().any(|item| matches!(&item.kind, ItemKind::Assistant { text, streaming: false }
                if text.contains(EXPECTED)));
            approved && executed && answered && s.status() == Status::Idle
        });
        if complete {
            let rows = std::fs::read_dir(data.join("mcp/calls")).unwrap().flatten()
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .flat_map(|file| file.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()).collect::<Vec<_>>())
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 1, "expected exactly one audited MCP call");
            assert_eq!(rows[0]["server"], "pg-magpie-calc");
            assert_eq!(rows[0]["tool"], "eval");
            assert_eq!(rows[0]["status"], "ok");
            println!("Pi tool {TOOL} returned {EXPECTED}; broker audit: {}", rows[0]);
            window.update(|_, cx| session.update(cx, |s, cx| s.release_if_idle(cx)));
            return;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    window.update(|_, cx| {
        for item in &session.read(cx).items {
            match &item.kind {
                ItemKind::Tool(tool) => eprintln!("Pi tool {} {:?}: {}", tool.name, tool.status, tool.output),
                ItemKind::Assistant { text, .. } | ItemKind::Notice { text, .. } => eprintln!("{text}"),
                _ => {}
            }
        }
    });
    panic!("Pi did not finish the verified Magpie tool call");
}

#[gpui_kit::test]
#[ignore = "requires isolated real CLI homes and project skill fixtures"]
fn real_project_slash_commands(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_PHASE3_REAL_QA").unwrap()).canonicalize().unwrap();
    assert!(cwd.starts_with("/private/tmp") || cwd.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    for key in ["DOLINA_DATA_DIR", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR", "CLAUDE_CONFIG_DIR", "XDG_DATA_HOME"] {
        let path = PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap();
        assert!(path.starts_with(cwd.parent().unwrap()));
    }
    let cases = [
        (AgentKind::Pi, "skill:project-argv", "skill:project-argv-check", "PROJECT_PI_OK PEAR_17"),
        (AgentKind::OpenCode, "qa-open-argv", "qa-open-argv", "PROJECT_OPEN_OK PEAR_17"),
        (AgentKind::Claude, "qa-claude-argv", "qa-claude-argv", "PROJECT_CLAUDE_OK PEAR_17"),
    ];
    palette_host(cx);
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        for (agent, _, _, _) in cases {
            let runtime = AgentRuntime::probe(agent);
            assert_eq!(runtime.status, AgentStatus::Ready, "{agent:?}: {:?}", runtime.error);
            cx.global_mut::<AgentHost>().replace(agent, runtime);
        }
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    for (agent, query, command, expected) in cases {
        let session = window.update(|window, cx| {
            if agent != AgentKind::Pi {
                workspace.update(cx, |this, cx| this.new_chat(Some(cwd.clone()), window, cx));
            }
            let session = workspace.read(cx).focused_session(cx).unwrap();
            session.update(cx, |s, cx| {
                if s.agent != agent { s.pick_agent(agent, cx).unwrap(); }
            });
            window.render_frame(cx);
            window.input(&format!("/{query}"), cx);
            session
        });
        wait_loopback(&mut window, command, |window| window.update(|_, cx| {
            crate::slash::suggestion_commands(session.read(cx), cx).iter().any(|entry| entry.name == command)
        }));
        window.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("slash-command-menu").visible());
            assert!(window.find(("slash-command", 0usize)).visible());
            window.click(("slash-command", 0usize), cx);
        });
        window.run_until_parked();
        window.update(|window, cx| {
            assert!(!session.read(cx).has_history());
            assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), format!("/{command} "));
            window.render_frame(cx);
            assert!(window.find("composer-command-chip").visible());
            window.input("PEAR_17", cx);
            window.press("enter", cx);
        });
        wait_real(&mut window, &session, expected, 1);
        window.update(|_, cx| {
            let id = session.read(cx).conversation_id().unwrap();
            let wire_text = format!("/{command} PEAR_17");
            assert!(agent_core::StageLog::read_stages(&store::conversation_store().stages(id)).iter().flatten()
                .any(|record| matches!(record, agent_core::Record::Out { frame, .. } if frame.to_string().contains(&wire_text))));
        });
        println!("{agent:?}: project command, chip, argument and service response verified");
        if agent == AgentKind::OpenCode && cwd.join(".opencode/commands/dolina-probe.md").is_file() {
            window.update(|window, cx| {
                window.input("/dolina-probe OPAL_82", cx);
                window.press("enter", cx);
            });
            wait_real(&mut window, &session, "OPENCODE_SLASH_OK OPAL_82", 1);
            window.update(|_, cx| {
                let id = session.read(cx).conversation_id().unwrap();
                let stages = agent_core::StageLog::read_stages(&store::conversation_store().stages(id));
                assert_eq!(stages.iter().flatten().filter(|record| matches!(record,
                    agent_core::Record::Out { frame, .. } if frame["method"] == "session/prompt"
                        && frame.to_string().contains("/dolina-probe OPAL_82"))).count(), 1);
            });
        }
        window.update(|_, cx| session.update(cx, |s, cx| s.release_if_idle(cx)));
    }
}

#[gpui_kit::test]
#[ignore = "requires OpenCode 2.4.5+ and an isolated real provider configuration"]
fn real_open_code_custom_command_streams_once(cx: &mut TestAppContext) {
    use agent_core::{Record, StageLog};
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_PHASE3_REAL_QA").unwrap()).canonicalize().unwrap();
    assert!(cwd.starts_with("/private/tmp") || cwd.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    for key in ["DOLINA_DATA_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
        let path = PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap();
        assert!(path.starts_with(cwd.parent().unwrap()));
    }
    let commands = cwd.join(".opencode/commands");
    std::fs::create_dir_all(&commands).unwrap();
    let mut fixture = std::fs::File::options().write(true).create_new(true)
        .open(commands.join("dolina-stream-verify.md")).unwrap();
    std::io::Write::write_all(&mut fixture,
        b"---\ndescription: Isolated streaming acceptance test\n---\nStart with $ARGUMENTS. Then provide 110 distinct one-line numbered statements about counting. Do not use tools.\n").unwrap();
    let agent = AgentKind::OpenCode;
    palette_host(cx);
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(agent);
        assert_eq!(runtime.status, AgentStatus::Ready, "{:?}", runtime.error);
        cx.global_mut::<AgentHost>().replace(agent, runtime);
        cx.global_mut::<AgentHost>().set_fixture_default(agent);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        window.input("/dolina-stream-verify", cx);
        session
    });
    wait_loopback(&mut window, "the real project command", |window| window.update(|_, cx| {
        crate::slash::suggestion_commands(session.read(cx), cx).iter().any(|command| command.name == "dolina-stream-verify")
    }));
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click(("slash-command", 0usize), cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.input("STREAM_ACCEPTANCE_739", cx);
        window.press("enter", cx);
    });
    let mut seen = std::collections::BTreeSet::new();
    wait_loopback(&mut window, "two different partial replies before completion", |window| window.update(|_, cx| {
        let s = session.read(cx);
        if s.status() == Status::Running {
            for item in &s.items {
                if let ItemKind::Assistant { text, streaming: true } = &item.kind
                    && text.contains("STREAM_ACCEPTANCE_739")
                { seen.insert(text.len()); }
            }
        }
        seen.len() >= 2
    }));
    wait_loopback(&mut window, "completed single stream", |window| window.update(|_, cx| session.read(cx).status() == Status::Idle));
    window.update(|_, cx| {
        let state = session.read(cx);
        assert_eq!(state.items.iter().filter(|item| matches!(&item.kind, ItemKind::Assistant { text, streaming: false }
            if text.contains("STREAM_ACCEPTANCE_739"))).count(), 1);
        let stages = StageLog::read_stages(&store::conversation_store().stages(state.conversation_id().unwrap()));
        let stage: Vec<_> = stages.iter().flatten().collect();
        assert_eq!(stage.iter().filter(|record| matches!(record, Record::Out { frame, .. }
            if frame["method"] == "session/prompt")).count(), 1);
        let finish = stage.iter().position(|record| matches!(record, Record::In { frame, .. }
            if frame["method"] == "dolina/opencode-command-result" && frame["params"]["outcome"] == "succeeded")).unwrap();
        assert!(stage[..finish].iter().filter(|record| matches!(record, Record::In { frame, .. }
            if frame["method"] == "dolina/opencode-command-text")).count() >= 2);
    });
}

#[gpui_kit::test]
#[ignore = "requires a real Claude Code CLI and an isolated test project"]
fn real_claude_tool_approval(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_PHASE3_REAL_QA").unwrap()).canonicalize().unwrap();
    assert!(cwd.starts_with("/private/tmp") || cwd.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    for key in ["DOLINA_DATA_DIR", "CLAUDE_CONFIG_DIR"] {
        let path = PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap();
        assert!(path.starts_with(cwd.parent().unwrap()));
    }
    palette_host(cx);
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(AgentKind::Claude);
        assert_eq!(runtime.status, AgentStatus::Ready, "{:?}", runtime.error);
        cx.global_mut::<AgentHost>().replace(AgentKind::Claude, runtime);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |s, cx| { s.pick_agent(AgentKind::Claude, cx).unwrap(); });
        window.render_frame(cx);
        session
    });
    for (file, choice, marker) in [
        ("denied.txt", agent_core::ApprovalChoice::Deny, "CLAUDE_DENIED"),
        ("allowed.txt", agent_core::ApprovalChoice::Allow, "CLAUDE_ALLOWED"),
    ] {
        let path = cwd.join(file);
        assert!(!path.exists());
        window.update(|window, cx| {
            window.input(&format!("Call the Write tool once to create {} with the exact contents dolina-approval. Do not use any other tools or retry. If denied reply only CLAUDE_DENIED; if successful reply only CLAUDE_ALLOWED.", path.display()), cx);
            window.press("enter", cx);
        });
        wait_loopback(&mut window, file, |window| window.update(|_, cx| {
            session.read(cx).pending().is_some()
        }));
        window.update(|window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
            let Some(Pending::Approval { item_id, tool }) = session.read(cx).pending() else { panic!("expected pending Write") };
            assert_eq!(tool.name, "write");
            assert_eq!(tool.input["path"].as_str(), path.to_str());
            assert!(!path.exists(), "the file was written before the user made a decision");
            session.update(cx, |s, cx| assert!(s.answer_approval(item_id, choice, None, "Isolated QA".into(), cx)));
        });
        wait_real(&mut window, &session, marker, 1);
        if choice == agent_core::ApprovalChoice::Allow {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "dolina-approval");
        } else { assert!(!path.exists()); }
    }
}

/// Run explicitly with copied, configured provider homes and a fresh
/// DOLINA_DATA_DIR. This exercises the real Session and workspace in
/// GPUI's headless platform, not the native macOS renderer.
#[gpui_kit::test]
#[ignore = "requires real model credentials in isolated provider homes"]
fn real_models_resume_in_same_project(cx: &mut TestAppContext) {
    // Stdout workers wake GPUI from real threads in this opt-in test.
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_PHASE3_REAL_QA").unwrap())
        .canonicalize()
        .unwrap();
    let data = PathBuf::from(std::env::var_os("DOLINA_DATA_DIR").unwrap())
        .canonicalize()
        .unwrap();
    assert!(
        cwd.starts_with(std::env::temp_dir().canonicalize().unwrap())
            || cwd.starts_with("/private/tmp")
    );
    for name in [
        "CODEX_HOME",
        "PI_CODING_AGENT_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
        "CLAUDE_CONFIG_DIR",
    ] {
        let path = PathBuf::from(std::env::var_os(name).unwrap())
            .canonicalize()
            .unwrap();
        assert!(path.starts_with(cwd.parent().unwrap()));
    }
    assert!(data.starts_with(cwd.parent().unwrap()));
    assert!(
        store::conversation_store()
            .list()
            .unwrap()
            .conversations
            .is_empty()
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let mut host = AgentHost::fixture();
        for agent in AgentKind::BUILTIN {
            let runtime = AgentRuntime::probe(agent);
            assert_eq!(
                runtime.status,
                AgentStatus::Ready,
                "{}: {:?}",
                agent.setup().name,
                runtime.error
            );
            host.replace(agent, runtime);
        }
        cx.set_global(host);
    });

    let cases = [
        (AgentKind::Pi, "PI_JUNIPER_53"),
        (AgentKind::Codex, "CODEX_CINNABAR_37"),
        (AgentKind::OpenCode, "OPENCODE_OBSIDIAN_19"),
        (AgentKind::Claude, "CLAUDE_SAFFRON_62"),
    ];
    let (mut window, workspace) = fixture_window(cx, &cwd);
    for (agent, marker) in cases {
        let session = window.update(|window, cx| {
            if agent != AgentKind::Pi {
                workspace.update(cx, |this, cx| this.new_chat(Some(cwd.clone()), window, cx));
            }
            workspace.read(cx).focused_session(cx).unwrap()
        });
        window.update(|window, cx| {
            session.update(cx, |s, cx| {
                if s.agent != agent {
                    s.pick_agent(agent, cx).unwrap();
                }
                s.set_approval(if agent == AgentKind::Claude { PermissionMode::Plan } else { PermissionMode::ReadOnly }, cx);
            });
            window.input(
                &format!("Remember {marker}. Reply with only this codeword. Do not use any tools."),
                cx,
            );
            window.press("enter", cx);
        });
        wait_real(&mut window, &session, marker, 1);
    }
    let before = store::conversation_store().list().unwrap().conversations;
    assert_eq!(before.len(), cases.len());
    assert!(
        before
            .iter()
            .all(|record| record.project == cwd && record.resume.is_some())
    );
    window.update(|window, cx| {
        for session in workspace.read(cx).open_sessions.clone() {
            session.update(cx, |s, cx| s.release_if_idle(cx));
        }
        window.remove_window();
    });
    drop(workspace);
    window.run_until_parked();

    let (mut reopened, workspace) = fixture_window(cx, &cwd);
    for (agent, marker) in cases {
        let saved = before
            .iter()
            .find(|row| row.agent == agent.descriptor().id)
            .unwrap();
        let summary = SessionSummary::from_record(saved.clone());
        let session = reopened.update(|window, cx| {
            workspace.update(cx, |w, cx| w.open_stored(&summary, window, cx));
            workspace.read(cx).focused_session(cx).unwrap()
        });
        wait_real(&mut reopened, &session, marker, 1);
        reopened.update(|window, cx| {
            assert_eq!(session.read(cx).agent, agent);
            // Keep this read-only after reopen, including on Pi.
            session.update(cx, |s, cx| s.set_approval(if agent == AgentKind::Claude { PermissionMode::Plan } else { PermissionMode::ReadOnly }, cx));
            window.input(
                "Reply only with the exact codeword I gave in the first message. Do not use tools.",
                cx,
            );
            window.press("enter", cx);
        });
        wait_real(&mut reopened, &session, marker, 2);
        let next = store::conversation_store().load(saved.id).unwrap();
        assert!(
            next.resume
                .as_ref()
                .unwrap()
                .same_session(saved.resume.as_ref().unwrap())
        );
        assert_eq!(next.project, cwd);
    }
    assert_eq!(
        store::conversation_store()
            .list()
            .unwrap()
            .conversations
            .len(),
        cases.len()
    );
}

#[gpui_kit::test]
#[ignore = "requires isolated loopback Pi and Codex model fixture configuration"]
fn both_approval_docks_wait_for_an_explicit_decision(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_PHASE3_APPROVAL_QA").unwrap())
        .canonicalize()
        .unwrap();
    for name in [
        "DOLINA_DATA_DIR",
        "CODEX_HOME",
        "PI_CODING_AGENT_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
    ] {
        let isolated = PathBuf::from(std::env::var_os(name).unwrap())
            .canonicalize()
            .unwrap();
        assert!(isolated.starts_with(cwd.parent().unwrap()));
    }
    assert!(
        cwd.starts_with(std::env::temp_dir().canonicalize().unwrap())
            || cwd.starts_with("/private/tmp")
    );
    assert!(
        store::conversation_store()
            .list()
            .unwrap()
            .conversations
            .is_empty()
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let mut host = AgentHost::fixture();
        for agent in [AgentKind::Pi, AgentKind::Codex] {
            let runtime = loopback_runtime(agent);
            host.replace(agent, runtime);
        }
        cx.set_global(host);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    for agent in [AgentKind::Pi, AgentKind::Codex] {
        let session = window.update(|window, cx| {
            if agent != AgentKind::Pi {
                workspace.update(cx, |this, cx| this.new_chat(Some(cwd.clone()), window, cx));
            }
            workspace.read(cx).focused_session(cx).unwrap()
        });
        window.update(|window, cx| {
            session.update(cx, |s, cx| {
                if s.agent != agent {
                    s.pick_agent(agent, cx).unwrap();
                }
            });
            window.input("Fixture: request the isolated test command", cx);
            window.press("enter", cx);
        });
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            window.executor().advance_clock(Duration::from_millis(25));
            window.run_until_parked();
            if window.update(|_, cx| session.read(cx).pending().is_some()) {
                break;
            }
            assert!(
                Instant::now() < until,
                "{} did not request approval",
                agent.setup().name
            );
            std::thread::sleep(Duration::from_millis(12));
        }
        window.update(|window, cx| {
            let Some(Pending::Approval { tool, .. }) = session.read(cx).pending() else {
                panic!("not an approval")
            };
            assert_eq!(tool.approval_prompt.is_some(), agent == AgentKind::Codex);
            window.render_frame(cx);
            window.press("enter", cx);
            assert_eq!(session.read(cx).status(), Status::NeedsApproval);
            assert!(!window.has_active_dialog(cx));
            assert!(window.find("dock-handoff").visible());
            window.click("dock-handoff", cx);
        });
        window.run_until_parked();
        window.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.has_active_dialog(cx));
            window.press("enter", cx);
            assert!(window.has_active_dialog(cx));
            assert_eq!(session.read(cx).status(), Status::NeedsApproval);
            window.press("escape", cx);
            assert!(!window.has_active_dialog(cx));
            assert_eq!(session.read(cx).status(), Status::NeedsApproval);
            workspace.update(cx, |workspace, cx| workspace.focus_pane(0, true, window, cx));
            window.render_frame(cx);
            window.press("down", cx);
            window.press("enter", cx);
        });
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            window.executor().advance_clock(Duration::from_millis(25));
            window.run_until_parked();
            let (idle, approved) = window.update(|_, cx| {
                let s = session.read(cx);
                (
                    s.status() == Status::Idle,
                    s.items
                        .iter()
                        .filter(|item| {
                            matches!(&item.kind, ItemKind::Tool(tool) if matches!(tool.approval,
                        Some(agent_core::ApprovalOutcome::Allowed { always:false, .. })))
                        })
                        .count(),
                )
            });
            if idle && approved == 1 {
                break;
            }
            assert!(
                Instant::now() < until,
                "{} did not settle once; approvals={approved}",
                agent.setup().name
            );
            std::thread::sleep(Duration::from_millis(12));
        }
        if agent == AgentKind::Pi {
            window.update(|_, cx| {
                let question = agent_core::Record::In { at: agent_core::now_ms(), frame: serde_json::json!({
                    "type": "extension_ui_request", "id": "handoff-question", "method": "confirm", "title": "要继续吗？"
                }) };
                session.update(cx, |session, cx| session.apply_records_for_test(&[question], false, cx));
            });
            window.run_until_parked();
            window.update(|window, cx| {
                window.render_frame(cx);
                window.press("enter", cx);
                assert!(!window.has_active_dialog(cx));
                assert!(window.find("dock-handoff").visible());
                for _ in 0..3 {
                    window.press("tab", cx);
                }
                window.press("enter", cx);
            });
            window.run_until_parked();
            window.update(|window, cx| {
                assert!(window.has_active_dialog(cx));
                window.press("escape", cx);
                assert!(matches!(session.read(cx).pending(), Some(Pending::Dialog { question, .. })
                    if question.request_id == "handoff-question" && question.answer.is_none()));
            });
        }
    }
}

struct ModelsFixture {
    _root: tempfile::TempDir,
    _cwd: tempfile::TempDir,
    pi: std::path::PathBuf,
    window: VisualTestContext,
    workspace: Entity<Workspace>,
}

fn models_fixture(cx: &mut TestAppContext) -> ModelsFixture {
    let root = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let pi = root.path().join("pi");
    std::fs::create_dir_all(&pi).unwrap();
    std::fs::create_dir_all(root.path().join("codex")).unwrap();
    let models = r#"{"providers":{"deepseek":{"name":"DeepSeek","baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","apiKey":"sk-test-1234567890",
        "models":[{"id":"deepseek-chat","name":"DeepSeek V4","contextWindow":128000,"input":["text"]},
                  {"id":"deepseek-reasoner","name":"DeepSeek R2","contextWindow":128000,"reasoning":true,"input":["text"]}]}}}"#;
    std::fs::write(pi.join("models.json"), models).unwrap();
    std::fs::write(pi.join("settings.json"), r#"{"defaultProvider":"deepseek","defaultModel":"deepseek-chat"}"#).unwrap();
    let paths = crate::model_config::Paths {
        home: root.path().into(),
        pi: pi.clone(),
        codex: root.path().join("codex"),
        opencode: root.path().join("opencode"),
        opencode_config: root.path().join("opencode-config"),
        keychain: false,
    };
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        let mut host = AgentHost::fixture();
        let model = |id: &str| ModelInfo { provider: "deepseek".into(), id: id.into(), name: id.into(), ..Default::default() };
        host.replace(AgentKind::Pi, AgentRuntime {
            binary: Some("/test/bin/pi".into()),
            status: AgentStatus::Ready,
            models: vec![model("deepseek-chat"), model("deepseek-reasoner")],
            default_model: Some(model("deepseek-chat")),
            ..Default::default()
        });
        cx.set_global(host);
    });
    let mut provider=crate::model_config::candidates(&paths).remove(0).1;
    provider.key=crate::model_config::KeyState::None;
    crate::model_config::change(&paths,|c|{
        c.providers.push(provider);
        c.default_model=Some(("pg-deepseek".into(),"deepseek-chat".into()));Ok(())
    }).unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|window, cx| {
        let page = cx.new(|cx| crate::model_settings::ModelsPage::with_paths(paths.clone(), window, cx));
        workspace.update(cx, |workspace, cx| {
            workspace.models_page = Some(page);
            workspace.show_settings(SettingsTab::Models, window, cx);
        });
    });
    window.run_until_parked();
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    ModelsFixture { _root: root, _cwd: cwd, pi, window, workspace }
}

fn open_add_provider(window: &mut VisualTestContext) {
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("ms-add", cx);
    });
    window.executor().advance_clock(Duration::from_millis(300));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("ms-provider-dialog").visible());
    });
}

#[gpui_kit::test]
fn magpie_picker_reveals_the_selected_route_on_open_and_filter(cx: &mut TestAppContext) {
    let ModelsFixture { _root, _cwd, mut window, workspace, .. } = models_fixture(cx);
    window.update(|window, cx| {
        window.press("escape", cx);
        let config = &mut cx.global_mut::<AgentHost>().catalog;
        let provider = &mut config.providers[0];
        provider.id = "magpie".into();
        provider.name = "Magpie".into();
        provider.managed = true;
        provider.models = (0..19).map(|i| crate::model_config::ProviderModel {
            id: format!("group{i}/flash"), name: format!("DeepSeek V4.1 · 分组{i}"), ..Default::default()
        }).collect();
        config.default_model = Some(("pg-magpie".into(), "group17/flash".into()));
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("model-picker-trigger", cx);
    });
    window.run_until_parked();
    for filter in [false, true] {
        window.update(|window, cx| {
            if filter { window.click(("model-group", 1usize), cx); }
            window.render_frame(cx);
            let bounds = window.find("model-rows").bounds();
            let row = window.find(("model-row", 17usize));
            assert_eq!(row.label(), Some("DeepSeek V4.1 · 分组17"));
            assert!(bounds.contains(&row.bounds().center()), "{bounds:?} {:?}", row.bounds());
        });
        window.run_until_parked();
    }
    window.update(|window, cx| {
        window.input("分组3", cx);
        window.render_frame(cx);
        assert_eq!(window.find(("model-row", 0usize)).label(), Some("DeepSeek V4.1 · 分组3"));
        window.click(("model-row", 0usize), cx);
    });
    window.run_until_parked();
    window.update(|_, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        assert_eq!(session.read(cx).model(cx).unwrap().id, "group3/flash");
    });
}

#[gpui_kit::test]
fn gemini_without_google_login_keeps_the_shared_model_and_draft(cx: &mut TestAppContext) {
    let ModelsFixture { _root, _cwd, mut window, workspace, .. } = models_fixture(cx);
    window.update(|window, cx| {
        let host = cx.global_mut::<AgentHost>();
        host.replace(AgentKind::Gemini, AgentRuntime {
            status: AgentStatus::NeedsLogin, binary: Some("/test/gemini".into()), ..Default::default()
        });
        assert!(host.usable(AgentKind::Gemini));
        window.press("escape", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.input("保留草稿", cx);
        window.click("agent-picker", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        let view = workspace.read(cx);
        let session = view.focused_session(cx).unwrap();
        let s = session.read(cx);
        assert_eq!(s.agent, AgentKind::Gemini);
        assert_eq!(s.model(cx).unwrap().id, "deepseek-chat");
        assert_eq!(s.mode(), PermissionMode::Ask);
        assert!(!s.gate && !s.has_history());
        assert_eq!(view.panes[0].read(cx).draft_text_for_test(cx), "保留草稿");
        assert!(window.try_find("model-groups").is_none());
    });
}

#[gpui_kit::test]
fn models_switch_requires_an_explicit_compatible_choice(cx: &mut TestAppContext) {
    let ModelsFixture { _root, _cwd, mut window, workspace, .. } = models_fixture(cx);
    window.update(|window, cx| {
        let host = cx.global_mut::<AgentHost>();
        // A native account still belongs to its original CLI.
        host.catalog.default_model = Some(("native:pi:deepseek".into(),"deepseek-chat".into()));
        host.replace(AgentKind::Codex, AgentRuntime {
            status: AgentStatus::NeedsLogin, binary: Some("/test/codex".into()), ..Default::default()
        });
        assert!(host.usable(AgentKind::Codex));
        let mut responses = host.catalog.providers.remove(0);
        responses.id = "other".into();
        responses.name = "Other".into();
        responses.api = crate::model_config::Api::Responses;
        host.catalog.providers.push(responses);
        window.press("escape",cx);
    });
    window.run_until_parked();
    for cancel in [true, false] {
        window.update(|window, cx| {
            window.render_frame(cx);
            if cancel {window.input("保留草稿",cx);}
            window.click("agent-picker",cx);
            window.press("down",cx);
            window.press("down",cx);
            window.press("enter",cx);
        });
        window.run_until_parked();
        window.update(|window,cx|{
            window.render_frame(cx);
            let s=workspace.read(cx).focused_session(cx).unwrap();
            assert!(window.find("model-groups").visible());
            window.press("enter",cx);
            assert_eq!(s.read(cx).agent,AgentKind::Pi);
            if cancel {window.press("escape",cx);} else {
                window.press("down",cx);
                window.press("enter",cx);
            }
        });
        window.run_until_parked();
        window.update(|window,cx|{
            window.render_frame(cx);
            let s=workspace.read(cx).focused_session(cx).unwrap();
            assert_eq!(s.read(cx).agent,if cancel{AgentKind::Pi}else{AgentKind::Codex});
            assert_eq!(s.read(cx).model(cx).unwrap().provider,if cancel{"native:pi:deepseek"}else{"pg-other"});
            assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx),"保留草稿");
            assert!(!s.read(cx).has_history());
        });
    }
}

#[gpui_kit::test]
fn models_page_edits_visibility_and_never_confirms_on_a_bare_enter(cx: &mut TestAppContext) {
    let ModelsFixture { _root, _cwd, pi, mut window, workspace } = models_fixture(cx);
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("models-page").visible());
        assert!(window.find(("ms-card", 0usize)).visible());
        window.click(("ms-expand",0usize),cx);
        window.render_frame(cx);
        // The new-chat default can't be hidden; the other model can.
        window.click(("ms-show", 0usize), cx);
        window.click(("ms-show", 1usize), cx);
        let hidden = &cx.global::<AgentHost>().catalog.hidden;
        assert!(!hidden.contains(&("pg-deepseek".into(),"deepseek-chat".into())));
        assert!(hidden.contains(&("pg-deepseek".into(),"deepseek-reasoner".into())));
        window.render_frame(cx);
        // A menu opens with nothing selected, so Enter does nothing.
        window.click(("ms-model-more-btn", 1usize), cx);
    });
    window.executor().advance_clock(Duration::from_millis(180));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("ms-menu").visible());
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("ms-menu").visible());
        window.press("escape", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("ms-add", cx);
    });
    window.executor().advance_clock(Duration::from_millis(300));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("ms-provider-dialog").visible());
        window.input("Local", cx);
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.find("ms-provider-dialog").visible());
        assert!(!std::fs::read_to_string(pi.join("models.json")).unwrap().contains("\"local\""));
        // Enter does activate a button the user tabbed to.
        // 名称 → 高级设置 → 服务地址 → 接口类型 → API Key → 显示 → 测试 → 手动添加 → 取消.
        for _ in 0..8 { window.press("tab", cx); }
        window.press("enter", cx);
    });
    window.executor().advance_clock(Duration::from_millis(300));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("ms-provider-dialog").is_none_or(|dialog| !dialog.visible()));
        assert!(!std::fs::read_to_string(pi.join("models.json")).unwrap().contains("\"local\""));
    });
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find(("ms-card", 0usize)).visible());
        assert!(workspace.read(cx).settings == Some(SettingsTab::Models));
    });
}

#[gpui_kit::test]
fn models_presets_keep_protocol_fields_optional(cx: &mut TestAppContext) {
    let ModelsFixture { _root, _cwd, mut window, .. } = models_fixture(cx);
    open_add_provider(&mut window);
    window.update(|window, cx| {
        assert!(window.find("ms-pv-api-box").visible());
        window.press("tab", cx);
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find("ms-pv-api-box").is_none_or(|field| !field.visible()));
        window.press("space", cx);
        window.render_frame(cx);
        assert!(window.find("ms-pv-api-box").visible());
        window.click(("ms-preset", 2usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("ms-pv-api-box").is_none_or(|field| !field.visible()));
        window.click("ms-advanced", cx);
        window.render_frame(cx);
        assert!(window.find("ms-pv-api-box").visible());
    });
}

#[gpui_kit::test]
fn models_provider_dialog_keeps_focus_after_testing(cx: &mut TestAppContext) {
    let ModelsFixture { _root, _cwd, mut window, .. } = models_fixture(cx);
    open_add_provider(&mut window);
    window.update(|window, cx| {
        // 名称 → 高级设置 → 服务地址 → 接口类型 → API Key → 显示 → 测试并获取模型.
        for _ in 0..6 { window.press("tab", cx); }
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        // The error row replaced the focused button; Esc must still reach the dialog.
        assert!(window.find("ms-pv-retry").visible());
        window.press("escape", cx);
    });
    window.executor().advance_clock(Duration::from_millis(300));
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("ms-provider-dialog").is_none_or(|dialog| !dialog.visible()));
    });
}

#[gpui_kit::test]
fn group_setup_switches_in_place_and_fills_from_one_agent(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        let models: Vec<ModelInfo> = ["opus", "gpt", "glm"].map(|id| ModelInfo { provider: "mock".into(), id: id.into(), ..Default::default() }).to_vec();
        cx.global_mut::<AgentHost>().replace(AgentKind::Pi, AgentRuntime {
            binary: Some(cwd.path().join("fixture-agent")),
            status: AgentStatus::Ready,
            default_model: models.first().cloned(),
            models,
            ..Default::default()
        });
        cx.global_mut::<AgentHost>().set_fixture_default(AgentKind::Pi);
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    let session = window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("gs-board").is_none());
        window.click("gs-mode-group", cx);
        workspace.read(cx).focused_session(cx).unwrap()
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("gs-board").visible());
        let group = session.read(cx).group.as_ref().expect("group mode");
        let models: Vec<&str> = group.seats.iter().map(|seat| seat.who.model.as_str()).collect();
        assert_eq!(models, ["opus", "gpt", "glm"]);
        assert_eq!(group.host_who().unwrap().model, "opus");
        assert_eq!(group.respondents().map(|seat| seat.who.model.as_str()).collect::<Vec<_>>(), ["gpt", "glm"]);
        assert!(window.find(("gs-crown", 0usize)).visible());
        assert!(window.find("gs-add").visible());

        window.press("enter", cx);
        assert!(session.read(cx).items.is_empty());
        assert_eq!(session.read(cx).group.as_ref().unwrap().seats.len(), 3);
        assert!(!session.read(cx).group.as_ref().unwrap().debate);

        window.click("gs-flow-debate", cx);
        assert!(session.read(cx).group.as_ref().unwrap().debate);
    });
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("gs-board").visible());
        window.click("gs-mode-single", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(session.read(cx).group.is_none());
        assert!(window.try_find("gs-board").is_none_or(|board| !board.visible()));
    });
}

#[gpui_kit::test]
fn group_reply_toast_reveals_the_selected_member_in_a_narrow_window(cx: &mut TestAppContext) {
    use crate::group::{Entry, Group, Seat, Who};

    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let mut group = Group::empty();
        group.seats = (0..5).map(|index| Seat { who: Who {
            agent: "pi".into(), provider: "fixture".into(), model: format!("model-{index}"),
            name: format!("Model with a long label {index}"), source: String::new(),
        }, effort: None }).collect();
        group.entries.push(Entry::User { id: 1, text: "测试".into(), count: 5 });
        let member = group.seats[4].who.key();
        session.update(cx, |session, cx| {
            session.group = Some(group);
            session.sync_group_rows(false, cx);
        });
        workspace.update(cx, |workspace, cx| {
            workspace.notify_group_reply(&session, member.clone(), "成员单独回复了你".into(), window, cx);
        });
        window.render_frame(cx);
        window.click("session-toast", cx);
        assert_eq!(session.read(cx).group.as_ref().unwrap().side.as_deref(), Some(member.as_str()));
        window.render_frame(cx);
        let viewport = window.find("gs-tabs").bounds();
        let selected = window.find(("gs-tab", 3usize)).bounds();
        assert!(selected.left() >= viewport.left() && selected.right() <= viewport.right());
    });
}

#[gpui_kit::test]
fn group_long_answers_scroll_independently_and_open_a_wider_reader(cx: &mut TestAppContext) {
    use crate::group::{Answer, Entry, Group, Seat, State, Who};

    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1800.), px(900.)));
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let mut group = Group::empty();
        group.seats = (0..4).map(|i| Seat { who: Who {
            agent: "pi".into(), provider: "fixture".into(), model: format!("m{i}"), name: format!("Member {i}"), source: String::new(),
        }, effort: None }).collect();
        let answers = group.respondents().enumerate().map(|(i, seat)| Answer {
            id: i as u64 + 10, who: seat.who.clone(), state: State::Running, phase: "正在回答".into(),
            text: "这里是一段可滚动的内容。\n\n".repeat(120), error: String::new(),
            took_ms: None, tokens: None, stance: None,
        }).collect();
        group.entries.push(Entry::Round { id: 2, n: 1, debate: false, answers });
        session.update(cx, |session, cx| { session.group = Some(group); session.sync_group_rows(false, cx); });
        window.render_frame(cx);
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        let first = window.find(("gc-tile", 10u64)).bounds();
        let last = window.find(("gc-tile", 12u64)).bounds();
        assert_eq!(first.top(), last.top());
        assert!((first.size.width - last.size.width).abs() <= px(1.));
        assert!(last.right() - first.left() > px(1080.));
        assert!(first.size.height > px(500.));
        let scroll = session.read(cx).group.as_ref().unwrap().answer_scroll(10);
        let other = session.read(cx).group.as_ref().unwrap().answer_scroll(11).handle;
        let thread_before = session.read(cx).scroller.read(cx).logical_scroll_top();
        assert!(scroll.handle.max_offset().y > px(200.));
        assert!(scroll.at_end());
        let other_before = other.offset();
        window.scroll(("gc-answer-body", 10u64), gpui_kit::ScrollDelta::Lines(gpui_kit::point(0., 8.)), cx);
        window.render_frame(cx);
        assert!(scroll.paused(), "body={:?}, offset={:?}, max={:?}, pointer={:?}",
            scroll.handle.bounds(), scroll.handle.offset(), scroll.handle.max_offset(), window.mouse_position());
        assert_eq!(other.offset(), other_before);
        assert_eq!(session.read(cx).scroller.read(cx).logical_scroll_top(), thread_before);
        let pos = scroll.handle.offset();
        session.update(cx, |session, cx| {
            if let Entry::Round { answers, .. } = &mut session.group.as_mut().unwrap().entries[0] {
                answers[0].text.push_str(&"生成时追加新内容。\n\n".repeat(20));
            }
            session.sync_group_rows(false, cx);
        });
        window.render_frame(cx);
        assert_eq!(scroll.handle.offset(), pos);
        window.click(("gc-latest", 10u64), cx);
        assert!(scroll.at_end());
        window.click(("gc-read", 10u64), cx);
        window.render_frame(cx);
        assert!(window.find("gs-feed").visible());
        let side = window.find("gs-feed").bounds();
        assert!(side.size.width >= px(620.));
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("gs-feed").is_none_or(|reader| !reader.visible()));

        // When the batch finishes, wheel input at a card's edge reaches the
        // outer transcript, so the round and the summary remain reachable.
        session.update(cx, |session, cx| {
            let group = session.group.as_mut().unwrap();
            if let Entry::Round { answers, .. } = &mut group.entries[0] {
                for answer in answers { answer.state = State::Done; }
            }
            let host = group.host_who().unwrap().clone();
            let people = group.respondents().map(|seat| seat.who.clone()).collect();
            group.entries.push(Entry::Summary { id: 3, v: 1, basis: "3 份回答".into(), count: 3, host, people, missing: vec![],
                state: State::Done, markdown: "**验收总结**\n\n1. 核对整页滚动".into(), legacy: None, error: String::new() });
            session.sync_group_rows(false, cx);
            session.scroller.update(cx, |list, cx| { list.scroll_to_item(0, cx); });
        });
        window.render_frame(cx);
        let transcript = session.read(cx).scroller.clone();
        let before = transcript.read(cx).logical_scroll_top();
        scroll.handle.set_offset(gpui_kit::point(px(0.), -scroll.handle.max_offset().y));
        window.scroll(("gc-answer-body", 10u64), gpui_kit::ScrollDelta::Lines(gpui_kit::point(0., -18.)), cx);
        assert_ne!(transcript.read(cx).logical_scroll_top(), before);
        transcript.update(cx, |list, cx| { list.scroll_to_item(0, cx); });
    });
    window.simulate_resize(gpui_kit::size(px(690.), px(720.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        let first = window.find(("gc-tile", 10u64)).bounds();
        let second = window.find(("gc-tile", 11u64)).bounds();
        let third = window.find(("gc-tile", 12u64)).bounds();
        assert!(first.size.width >= px(270.));
        assert_eq!(second.size.width, first.size.width);
        assert_eq!(second.top(), first.top());
        assert_eq!(second.left() - first.right(), px(12.));
        assert_eq!(third.left(), first.left());
        assert_eq!(third.top() - first.bottom(), px(12.));
    });
    window.simulate_resize(gpui_kit::size(px(560.), px(720.)));
    window.update(|window, cx| {
        window.render_frame(cx);
        let first = window.find(("gc-tile", 10u64)).bounds();
        let second = window.find(("gc-tile", 11u64)).bounds();
        assert!(first.size.width >= px(270.) && first.size.width <= px(560.));
        assert_eq!(second.left(), first.left());
        assert_eq!(second.top() - first.bottom(), px(12.));
    });
}

#[gpui_kit::test]
fn group_host_markdown_renders_while_streaming_without_allowing_handoff(cx: &mut TestAppContext) {
    use crate::group::{Entry, Group, State, Who};

    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1150.), px(700.)));
    let session = window.update(|window, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let host = Who::of(AgentKind::Pi, None);
        let mut group = Group::empty();
        group.entries.push(Entry::Summary { id: 7, v: 1, basis: "基于 2 份回答".into(), count: 2, host, people: vec![],
            missing: vec![], state: State::Running, markdown: "# 主持自定标题\n\n> 保留引用和字面格式".into(), legacy: None, error: String::new() });
        session.update(cx, |session, cx| { session.group = Some(group); session.sync_group_rows(false, cx); });
        window.render_frame(cx);
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find(("gc-summary-prose", 7u64)).visible());
        assert!(window.try_find(("gc-execute", 7u64)).is_none());

        session.update(cx, |session, cx| {
            if let Entry::Summary { markdown, state, .. } = &mut session.group.as_mut().unwrap().entries[0] {
                markdown.push_str("\n\n- 这条是刚追加的。");
                *state = State::Done;
            }
            session.sync_group_rows(false, cx);
        });
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find(("gc-summary-prose", 7u64)).visible());
        assert!(window.find(("gc-execute", 7u64)).visible());
    });
}

#[gpui_kit::test]
fn entering_group_seat_scales_without_moving_its_slot(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    window.update(|window, cx| {
        cx.set_reduce_motion(false);
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |session, cx| {
            session.set_group_mode(true, cx);
            let group = session.group.as_mut().unwrap();
            group.mode_switched = None;
            group.seat_entered = Some((0, Instant::now() + Duration::from_secs(1)));
            cx.notify();
        });
        window.render_frame(cx);
        let slot = window.find(("gs-slot", 0usize)).bounds();
        let entering = window.find(("gs-seat", 0usize)).bounds();
        assert!((entering.size.width - slot.size.width * 0.95).abs() <= px(1.));
        assert!((entering.size.height - slot.size.height * 0.95).abs() <= px(1.));
        assert!((entering.center().x - slot.center().x).abs() <= px(1.));
        assert!((entering.center().y - slot.center().y).abs() <= px(1.));

        session.update(cx, |session, cx| {
            session.group.as_mut().unwrap().seat_entered = Some((0, Instant::now() - Duration::from_secs(1)));
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(window.find(("gs-slot", 0usize)).bounds(), slot);
        assert_eq!(window.find(("gs-seat", 0usize)).bounds(), slot);

        cx.set_reduce_motion(true);
        session.update(cx, |session, cx| {
            session.group.as_mut().unwrap().seat_entered = Some((0, Instant::now() + Duration::from_secs(1)));
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(window.find(("gs-seat", 0usize)).bounds(), slot);
    });
}

/// Exercise the real Agent and real model with an intentionally small automatic
/// threshold, through the same Session and timeline as the desktop. Does not
/// require a second macOS window and never sends a manual compaction command.
#[gpui_kit::test]
#[ignore = "requires an isolated real Agent configuration with a low automatic compaction threshold"]
fn real_automatic_context_compaction(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let kind = AgentKind::from_id(&std::env::var("DOLINA_AUTO_QA_AGENT").unwrap()).unwrap();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_AUTO_QA_PROJECT").unwrap()).canonicalize().unwrap();
    assert!(cwd.starts_with("/private/tmp") || cwd.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    for key in ["DOLINA_DATA_DIR", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR", "CODEX_HOME",
        "CLAUDE_CONFIG_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
        let path = PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap();
        assert!(path.starts_with(cwd.parent().unwrap()));
    }
    let store = store::conversation_store();
    assert!(store.list().unwrap().conversations.is_empty(), "use a fresh Dolina data directory");
    palette_host(cx);
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        let runtime = AgentRuntime::probe(kind);
        assert_eq!(runtime.status, AgentStatus::Ready, "{kind:?}: {:?}", runtime.error);
        let host = cx.global_mut::<AgentHost>();
        host.replace(kind, runtime);
        host.set_fixture_default(kind);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let reply_count = |window: &mut VisualTestContext| window.update(|_, cx| {
        session.read(cx).items.iter().filter(|item| matches!(&item.kind,
            ItemKind::Assistant { text, streaming: false } if !text.trim().is_empty())).count()
    });
    let wait_reply = |window: &mut VisualTestContext, before| {
        wait_loopback(window, "finished real model reply", |window| {
            let idle = window.update(|_, cx| {
                let s = session.read(cx);
                assert!(s.last_error().is_none(), "{kind:?}: {:?}", s.last_error());
                s.status() == Status::Idle
            });
            idle && reply_count(window) > before
        });
    };
    let padding = std::env::var("DOLINA_AUTO_QA_PADDING").ok().and_then(|s| s.parse().ok()).unwrap_or(1400);
    for n in 1..=4 {
        let marker = format!("AUTO_CONTEXT_OK_{n}");
        let prompt = format!("This is a no-tools test. Do not use tools. Reply with only {marker}. Ignore this harmless padding:\n{}",
            " pear peach plum".repeat(padding / 3));
        let before = reply_count(&mut window);
        window.update(|_, cx| {
            session.update(cx, |s, cx| {
                assert_eq!(s.agent, kind);
                assert!(s.submit(prompt, crate::session::Submission::Send, cwd.clone(), false, cx),
                    "could not submit real {kind:?} turn {n}: {:?}", s.last_error());
            });
        });
        wait_reply(&mut window, before);
        let (used, reported, failed) = window.update(|_, cx| {
            let s = session.read(cx);
            let reported = s.items.iter().find_map(|item| match &item.kind {
                ItemKind::Notice { text, .. } if text.starts_with("已自动压缩上下文 ") => Some(text.clone()),
                _ => None,
            });
            let failed = s.items.iter().find_map(|item| match &item.kind {
                ItemKind::Notice { text, .. } if text.starts_with("压缩没有完成：") => Some(text.clone()),
                _ => None,
            });
            (s.state().context_tokens(), reported, failed)
        });
        assert!(failed.is_none(), "{kind:?}: {failed:?}");
        println!("{kind:?} real turn {n}: used={used:?}, timeline={reported:?}");
        if reported.is_some() {
            let metadata = store.list().unwrap().conversations.remove(0);
            let frames = agent_core::StageLog::read_stages(&store.active_stages(&metadata));
            let native = frames.iter().flatten().any(|record| match record {
                agent_core::Record::In { frame, .. } => match kind {
                    AgentKind::Pi => frame["type"] == "compaction_end" && frame["aborted"] == false && frame["errorMessage"].is_null(),
                    AgentKind::Codex => frame["method"] == "item/completed" && frame["params"]["item"]["type"] == "contextCompaction",
                    AgentKind::Claude => frame["subtype"] == "compact_boundary" && frame["compact_metadata"]["trigger"] == "auto",
                    AgentKind::OpenCode => frame["params"]["update"]["sessionUpdate"] == "compaction_update"
                        && frame["params"]["update"]["status"] == "completed",
                    AgentKind::Gemini | AgentKind::Plugin(_) => false,
                },
                _ => false,
            });
            assert!(native, "{kind:?} timeline entry had no native completion event");
            assert!(!frames.iter().flatten().any(|record| matches!(record, agent_core::Record::Out { frame, .. }
                if frame["type"] == "compact" || frame["method"] == "thread/compact/start")));
            if used.is_none() {
                // Pi can compact after finishing the reply that crossed the
                // threshold. There is no measured post-compaction usage yet.
                let marker = "AUTO_CONTEXT_AFTER_OK";
                let before = reply_count(&mut window);
                window.update(|_, cx| {
                    session.update(cx, |s, cx| assert!(s.submit(
                        format!("Reply only {marker}. Do not use tools."), crate::session::Submission::Send, cwd.clone(), false, cx,
                    )));
                });
                wait_reply(&mut window, before);
                wait_loopback(&mut window, "usage from the next real reply", |window| {
                    window.update(|_, cx| session.read(cx).state().context_tokens().is_some())
                });
                let after = window.update(|_, cx| session.read(cx).state().context_tokens());
                println!("{kind:?} next real reply after compaction: used={after:?}");
            }
            window.update(|_, cx| session.update(cx, |s, cx| s.release_if_idle(cx)));
            return;
        }
    }
    panic!("{kind:?} completed four real turns without an automatic compaction note");
}

#[gpui_kit::test]
fn mcp_write_approval_is_one_dock_card_that_waits_for_an_explicit_choice(cx: &mut TestAppContext) {
    use crate::extensions::approval::{Gate, Outcome};
    use crate::session::McpState;
    use agent_core::Record;
    use serde_json::json;

    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        cx.global_mut::<AgentHost>().replace(AgentKind::Pi, AgentRuntime {
            status: AgentStatus::Ready,
            binary: Some(cwd.path().join("fixture-agent")),
            ..Default::default()
        });
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1100.), px(760.)));
    let project = cwd.path().canonicalize().unwrap().to_string_lossy().into_owned();
    let session = window.update(|_, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |state, cx| {
            if state.agent != AgentKind::Pi {
                state.pick_agent(AgentKind::Pi, cx).unwrap();
            }
            state.apply_records_for_test(&[Record::In { at: 1, frame: json!({"type":"tool_execution_start",
                "toolCallId":"mcp1","toolName":"mcp__notes__save_note","args":{"text":"本次验收记录"}}) }], false, cx);
            let gate = Gate::listen().unwrap();
            gate.begin_with_project_rules(true, true);
            state.attach_gate_for_test(gate, cx);
        });
        session
    });
    let answer = window.update(|_, cx| {
        session.read(cx).extension_gate_for_test().unwrap().ask_for_test("notes", "save_note", Some(project.clone()))
    });
    let wait = |window: &mut VisualTestContext, done: &dyn Fn(&Session) -> bool| {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            window.executor().advance_clock(Duration::from_millis(150));
            window.run_until_parked();
            if window.update(|_, cx| done(session.read(cx))) { break; }
            assert!(Instant::now() < until, "the MCP approval did not reach the conversation");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(&mut window, &|state| matches!(state.mcp_call("mcp1").map(|call| call.state), Some(McpState::Waiting(_))));
    window.update(|window, cx| {
        window.render_frame(cx);
        let state = session.read(cx);
        assert_eq!(state.status(), Status::NeedsApproval);
        assert_eq!(state.sidebar_activity().map(|(what, _)| what).as_deref(), Some("notes · save_note"));
        assert!(!state.mcp_prompt_asked_by_agent(state.extension_prompt().unwrap().id));
        assert!(window.find("mcp-approval-preview").visible());
        for index in 0..3usize {
            assert!(window.find(("dock-option", index)).visible());
        }
        assert!(window.try_find(("dock-option", 3usize)).is_none());
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(session.read(cx).extension_prompt().is_some(), "a bare Enter must not decide");
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
    });
    assert_eq!(answer.join().unwrap(), Outcome::Project);
    wait(&mut window, &|state| state.mcp_call("mcp1").map(|call| call.state) == Some(McpState::Decided(Outcome::Project)));
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(session.read(cx).extension_prompt().is_none());
        let row = session.read(cx).items.iter().find(|item| matches!(&item.kind, ItemKind::Tool(tool) if tool.call_id == "mcp1")).unwrap().id;
        assert!(window.find(("mcp-rule-manage", row)).visible());
        window.click(("mcp-rule-manage", row), cx);
    });
    window.run_until_parked();
    window.update(|_, cx| {
        let workspace = workspace.read(cx);
        assert!(workspace.settings == Some(SettingsTab::Mcp));
        assert!(workspace.extension_jump.as_ref().is_some_and(|jump| jump.tab == SettingsTab::Mcp));
    });

    window.update(|_, cx| session.read(cx).extension_gate_for_test().unwrap().note_auto_for_test("notes", "save_note", &project));
    for _ in 0..3 {
        window.executor().advance_clock(Duration::from_millis(150));
        window.run_until_parked();
    }
    window.update(|_, cx| session.update(cx, |state, cx| state.apply_records_for_test(&[
        Record::In { at: 2, frame: json!({"type":"tool_execution_start",
            "toolCallId":"mcp2","toolName":"mcp__notes__save_note","args":{"text":"第二条"}}) },
        Record::In { at: 3, frame: json!({"type":"tool_execution_end","toolCallId":"mcp2","toolName":"mcp__notes__save_note",
            "result":{"content":[{"type":"text","text":"ok"}],"details":{}},"isError":false}) },
    ], false, cx)));
    wait(&mut window, &|state| state.mcp_call("mcp2").map(|call| call.state) == Some(McpState::Decided(Outcome::Auto)));
}

#[gpui_kit::test]
#[ignore = "requires an empty, isolated DOLINA_DATA_DIR; offline"]
fn delegation_only_conversation_is_saved_once_and_waits_for_its_first_prompt(cx: &mut TestAppContext) {
    let data = PathBuf::from(std::env::var_os("DOLINA_DATA_DIR").unwrap()).canonicalize().unwrap();
    assert!(data.starts_with(std::env::temp_dir().canonicalize().unwrap()) || data.starts_with("/private/tmp"));
    let index = store::conversation_store();
    assert!(index.list().unwrap().conversations.is_empty());
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let text = "\n  请审查登录流程的需求和测试覆盖\n补充说明第二行";
    let first = window.update(|_, cx| session.update(cx, |s, _| s.register_delegation(text, cwd.path().into()))).unwrap();
    let again = window.update(|_, cx| session.update(cx, |s, _| s.register_delegation("另一条委派", cwd.path().into()))).unwrap();
    assert_eq!(first, again, "a second delegation reuses the conversation");
    let saved = index.list().unwrap().conversations;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, first);
    assert_eq!(saved[0].title, "请审查登录流程的需求和测试覆盖");
    assert!(saved[0].awaiting_first_prompt, "no native session exists before the first prompt");
    assert!(saved[0].resume.is_none());
}

#[gpui_kit::test]
#[ignore = "requires an isolated home, a real CLI, and a loopback Magpie mock"]
fn unified_model_without_native_account(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = PathBuf::from(std::env::var_os("DOLINA_MODEL_QA").unwrap()).canonicalize().unwrap();
    assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()) || root.starts_with("/private/tmp"));
    for name in ["DOLINA_DATA_DIR", "HOME", "GEMINI_CLI_HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "PI_CODING_AGENT_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        assert!(PathBuf::from(std::env::var_os(name).unwrap()).canonicalize().unwrap().starts_with(&root));
    }
    let agent = AgentKind::from_id(&std::env::var("DOLINA_QA_AGENT").unwrap()).unwrap();
    let cwd = root.join("project");
    let settings = root.join("home/.gemini/settings.json");
    let oauth = r#"{"security":{"auth":{"selectedType":"oauth-personal"}}}"#;
    if agent == AgentKind::Gemini {
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, oauth).unwrap();
    }
    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        host.catalog = crate::model_config::read(&crate::model_config::Paths::detect());
        assert_eq!(host.catalog.providers.len(), 1);
        assert_eq!(host.catalog.default_model.as_ref().unwrap().0, "pg-magpie");
        let runtime = AgentRuntime::probe(agent);
        assert!(runtime.binary.is_some());
        host.replace(agent, runtime);
        assert!(host.usable(agent), "{:?}", host.get(agent).error);
        host.set_fixture_default(agent);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let source = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    window.update(|_, cx| {
        source.update(cx, |state, cx| {
            assert_eq!(state.agent, agent);
            if agent != AgentKind::Gemini { state.set_approval(PermissionMode::ReadOnly, cx); }
            assert!(state.submit("Reply OK only".into(), crate::session::Submission::Send, cwd.clone(), false, cx));
        });
    });
    wait_for(&mut window, "mock gateway reply", Duration::from_secs(28), |window| window.update(|_, cx| {
        let s = source.read(cx);
        assert!(!s.gate);
        s.status() == Status::Idle && s.items.iter().any(|i| matches!(&i.kind, ItemKind::Assistant { text, streaming:false } if text.trim()=="OK"))
    }));
    window.update(|_, cx| {
        let record = source.read(cx).summary().unwrap().record.unwrap();
        assert_eq!(record.model_route, cx.global::<AgentHost>().catalog.default_model);
        if agent == AgentKind::Gemini {
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), oauth);
            let id = source.read(cx).state().provider_session_id.as_deref().unwrap();
            let usage = crate::context_usage::gemini(id, &[], true).unwrap();
            assert!(usage.file.unwrap().canonicalize().unwrap().starts_with(root.join("data/gemini-managed")));
            assert!(crate::context_usage::gemini(id, &[], false).is_none());
        }
        if agent != AgentKind::Gemini { source.update(cx, |s,cx| s.release_if_idle(cx)); }
    });
    if agent == AgentKind::Gemini {
        use crate::model_config::{self, Api, ProviderSpec};
        window.update(|_, cx| {
            let paths = model_config::Paths::detect();
            let host = cx.global_mut::<AgentHost>();
            let url = host.catalog.providers[0].base_url.trim_end_matches("/v1").to_owned() + "/direct";
            assert!(url.starts_with("http://127.0.0.1:"));
            let models = model_config::fetch_models(&url, Api::Google, None).unwrap().models;
            assert_eq!(models[0].id, "direct-second");
            model_config::save_provider(&paths, &ProviderSpec {
                id: "direct".into(), name: "Direct".into(), api: Api::Google,
                base_url: format!("{url}/v1beta"), models, key: None,
            }, false).unwrap();
            host.catalog = model_config::read(&paths);
            let p = host.catalog.provider("direct").unwrap();
            let model = p.info(&p.models[0]);
            source.update(cx, |s, cx| {
                s.set_model(model.clone(), cx);
                assert_eq!(s.model(cx).unwrap().id, model.id);
                assert!(s.submit("Continue".into(), crate::session::Submission::Send, cwd.clone(), false, cx));
            });
        });
        wait_for(&mut window, "direct Gemini continuation", Duration::from_secs(28), |window| window.update(|_, cx| {
            let s = source.read(cx);
            assert!(!s.gate);
            s.status() == Status::Idle && s.items.iter().any(|i| matches!(&i.kind, ItemKind::Assistant { text, streaming:false } if text.trim()=="RESUMED"))
        }));
        window.update(|_, cx| source.update(cx, |s,cx| s.release_if_idle(cx)));
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), oauth);
    }
}

#[gpui_kit::test]
#[ignore = "dev/verify-shared-models.mjs starts an isolated provider and CLI home"]
fn shared_models_across_sessions(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = PathBuf::from(std::env::var_os("DOLINA_MODEL_QA").unwrap())
        .canonicalize()
        .unwrap();
    assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()) || root.starts_with("/private/tmp"));
    for name in [
        "DOLINA_DATA_DIR",
        "HOME",
        "GEMINI_CLI_HOME",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "PI_CODING_AGENT_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        assert!(
            PathBuf::from(std::env::var_os(name).unwrap())
                .canonicalize()
                .unwrap()
                .starts_with(&root)
        );
    }
    let live = std::env::var_os("DOLINA_MODELS_LIVE").is_some();
    let expected = std::fs::read_to_string(root.join("project/probe.txt")).unwrap();
    let agent = AgentKind::from_id(&std::env::var("DOLINA_QA_AGENT").unwrap()).unwrap();
    let cwd = root.join("project");
    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        host.catalog = crate::model_config::read(&crate::model_config::Paths::detect());
        assert!(
            host.catalog
                .providers
                .iter()
                .all(|p| p.base_url.starts_with("http://127.0.0.1:"))
        );
        let runtime = AgentRuntime::probe(agent);
        println!("agent {} {:?}", agent.setup().name, runtime.version);
        assert!(runtime.binary.is_some());
        host.replace(agent, runtime);
        assert!(host.usable(agent));
        host.set_fixture_default(agent);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let source = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    for turn in 0..2 {
        let before = window.update(|_, cx| {
            source.update(cx, |s, cx| {
                if turn == 0 {
                    if let Some(mode) = agent.descriptor().read_only_mode {
                        s.set_approval(mode, cx);
                    }
                } else {
                    let p = cx.global::<AgentHost>().catalog.provider("magpie").unwrap();
                    s.set_model(p.info(&p.models[0]), cx);
                    assert_eq!(s.model(cx).unwrap().provider, "pg-magpie");
                }
                let before = s.items.len();
                let prompt = if turn == 1 {
                    "Repeat the exact code you just returned. No tools, no explanation."
                } else if live {
                    "Use your file reading tool to read only ./probe.txt in this empty test project. \
                     Reply only with the code in that file. No other actions."
                } else {
                    "Reply OK only"
                };
                assert!(s.submit(prompt.into(), crate::session::Submission::Send, cwd.clone(), false, cx));
                before
            })
        });
        let timeout = Duration::from_secs(if live { 95 } else { 28 });
        wait_for(&mut window, "shared model reply", timeout, |window| {
            window.update(|_, cx| {
                let s = source.read(cx);
                assert!(!s.gate);
                let items = &s.items[before.min(s.items.len())..];
                for item in items {
                    if let ItemKind::Notice { level: agent_core::Level::Error, text } = &item.kind {
                        panic!("model error: {}", text.chars().take(150).collect::<String>());
                    }
                }
                s.status() == Status::Idle && items.iter().any(|i| {
                    matches!(&i.kind, ItemKind::Assistant { text, streaming: false } if text.contains(&expected))
                })
            })
        });
        window.update(|_, cx| {
            source.update(cx, |s, cx| {
                let record = s.summary().unwrap().record.unwrap();
                assert_eq!(
                    record.model_route.unwrap().0,
                    if turn == 0 { "pg-direct" } else { "pg-magpie" }
                );
                if turn == 0 && live {
                    assert!(s.items.iter().any(|i| matches!(i.kind, ItemKind::Tool(_))))
                }
                s.release_if_idle(cx);
                println!("turn {} verified", turn + 1);
            })
        });
    }
}

#[gpui_kit::test]
fn notification_page_keeps_individual_controls_and_never_selects_actions_on_entry(cx: &mut TestAppContext) {
    use crate::notifications::Key;
    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    window.update(|window, cx| {
        workspace.update(cx, |ws, cx| ws.show_settings(SettingsTab::General,window,cx));
        window.render_frame(cx);
        window.click("settings-nav-通知",cx);
        window.render_frame(cx);
        window.press("enter",cx);
        assert!(workspace.read(cx).settings==Some(SettingsTab::Notifications));
        assert!(!workspace.read(cx).alerts.prefs.enabled);
        window.click("notification-Enabled",cx);
        window.render_frame(cx);
        assert!(window.find("notification-test").visible());
        for key in [Key::Approval,Key::Question,Key::Failure,Key::Reply,Key::Team,Key::Automation,Key::Sound,Key::Project] {
            let old=workspace.read(cx).alerts.prefs.clone();
            window.click(SharedString::from(format!("notification-{key:?}")),cx);
            window.render_frame(cx);
            assert_ne!(workspace.read(cx).alerts.prefs.get(key),old.get(key));
        }
        let choices=workspace.read(cx).alerts.prefs.clone();
        window.click("notification-Enabled",cx);
        window.render_frame(cx);
        window.click("notification-Approval",cx);
        assert!(!workspace.read(cx).alerts.prefs.get(Key::Approval));
        window.click("notification-Enabled",cx);
        assert_eq!(workspace.read(cx).alerts.prefs,choices);
    });
    window.simulate_resize(gpui_kit::size(px(900.),px(560.)));
    window.update(|window,cx|{
        window.render_frame(cx);
        assert!(window.find("notification-Enabled").visible());
        window.press("escape",cx);
        assert!(workspace.read(cx).settings.is_none());
    });
}

#[test]
fn permission_menus_and_cross_engine_bounds() {
    use PermissionMode::*;
    for agent in [AgentKind::Codex, AgentKind::Claude, AgentKind::Pi, AgentKind::OpenCode, AgentKind::Gemini] {
        let descriptor = agent.descriptor();
        assert_eq!(descriptor.default_mode, Ask);
        let modes = descriptor.conversation_modes().map(|entry| entry.mode).collect::<Vec<_>>();
        if matches!(agent, AgentKind::Codex | AgentKind::Claude) {
            assert_eq!(modes, [Ask, AcceptEdits, Auto, Bypass]);
        } else {
            assert_eq!(modes, [Ask, AcceptEdits, Bypass]);
            assert_eq!(descriptor.inherited_mode(AgentKind::Codex.descriptor(), Auto), Some(AcceptEdits));
        }
        assert_eq!(descriptor.inherited_mode(AgentKind::Pi.descriptor(), Ask), Some(Ask));
        assert!(matches!(descriptor.inherited_mode(AgentKind::Codex.descriptor(), ReadOnly), None | Some(ReadOnly | Plan)));
    }
    assert_eq!(AgentKind::Codex.descriptor().inherited_mode(AgentKind::Pi.descriptor(), AcceptEdits), Some(Ask));
}

#[gpui_kit::test]
fn concurrent_delegates_keep_separate_approval_targets(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;
    ui_tests::palette_host(cx);
    let dir = tempfile::tempdir().unwrap();
    let (mut window, workspace) = ui_tests::fixture_window(cx, dir.path());
    let (parent, children) = window.update(|_, cx| {
        let parent = workspace.read(cx).focused_session(cx).unwrap();
        let children = ["one", "two"].map(|name| {
            let child = cx.new(|cx| Session::delegate(dir.path().into(), AgentKind::Pi, Some(uuid::Uuid::new_v4()), cx));
            child.update(cx, |s, cx| {
                s.inherit_permissions(&parent, cx);
                assert_eq!(s.mode(), PermissionMode::Ask);
                s.apply_records_for_test(&[
                    Record::In {at:1,frame:json!({"type":"tool_execution_start","toolCallId":"cmd","toolName":"bash","args":{"command":name}})},
                    Record::In {at:2,frame:json!({"type":"extension_ui_request","id":"same","method":"select","title":"dolina-approval:cmd","options":["allow","allow-session","deny"]})}
                ], false, cx);
            });
            parent.update(cx, |s,cx| s.relay_request(&child, name, true, cx));
            child
        });
        (parent, children)
    });
    window.run_until_parked();
    for (i, child) in [&children[0], &children[1], &children[0]].into_iter().enumerate() {
        window.update(|w, cx| {
            w.render_frame(cx);
            assert_eq!(parent.read(cx).status(), Status::NeedsApproval);
            assert_eq!(parent.read(cx).request_owner().unwrap().1, *child);
            assert!(w.find(("dock-option", 0usize)).visible());
            w.press("enter", cx);
            assert!(child.read(cx).has_request());
            if i == 0 {
                w.press("down", cx);
                // Cancellation and the next request arrive in the same frame.
                child.update(cx, |s, cx| s.apply_records_for_test(&[
                    Record::Out { at: 3, frame: json!({"type":"extension_ui_response","id":"same","cancelled":true}) },
                    Record::In { at: 4, frame: json!({"type":"tool_execution_start","toolCallId":"next","toolName":"bash","args":{"command":"next"}}) },
                    Record::In { at: 5, frame: json!({"type":"extension_ui_request","id":"second","method":"select","title":"dolina-approval:next","options":["allow","allow-session","deny"]}) },
                ], false, cx));
                assert!(child.read(cx).has_request());
                parent.update(cx, |s, cx| s.relay_request(child, "one", true, cx));
            } else {
                parent.update(cx, |s, cx| s.relay_request(child, "", false, cx));
            }
        });
        window.run_until_parked();
    }
    window.update(|_, cx| assert!(parent.read(cx).request_owner().is_none()));
}

/// Another agent's own skill reaches this agent through the skill index, and the
/// skill's service is called through the single merged Dolina server.
#[gpui_kit::test]
#[ignore = "requires real Agents, the Magpie gateway and isolated homes under DOLINA_SHARE_QA"]
fn real_shared_agent_skill_and_merged_mcp(cx: &mut TestAppContext) {
    use crate::extensions::{Library, Transport};
    use crate::session::Pending;
    use agent_core::ApprovalChoice;
    use std::fs;

    cx.executor().allow_parking();
    let root = PathBuf::from(std::env::var_os("DOLINA_SHARE_QA").unwrap()).canonicalize().unwrap();
    assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()) || root.starts_with("/private/tmp"));
    for name in ["DOLINA_DATA_DIR", "HOME", "GEMINI_CLI_HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR",
        "PI_CODING_AGENT_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        assert!(PathBuf::from(std::env::var_os(name).unwrap()).canonicalize().unwrap().starts_with(&root), "{name} must be isolated");
    }
    let agent = AgentKind::from_id(&std::env::var("DOLINA_QA_AGENT").unwrap()).unwrap();
    // The test harness cannot serve the merged MCP bridge by itself.
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    // Optional runs: the agent's own login without Dolina's model routing, the user
    // refusing Dolina's write confirmation, and a follow-up knowledge base question.
    let native = std::env::var_os("DOLINA_QA_NATIVE").is_some();
    let deny = std::env::var_os("DOLINA_QA_DENY").is_some();
    let ask_knowledge = std::env::var_os("DOLINA_QA_KNOWLEDGE").is_some();
    // Who gets the skill and the service: only this agent, only another one, the owner's
    // skill turned off, both unified switches off, Dolina's own skill for this agent or
    // another one, or the owner's service shared through Dolina.
    let case = std::env::var("DOLINA_QA_CASE").unwrap_or_default();
    assert!(["", "only-self", "only-other", "owner-off", "direct", "dolina-only-self", "dolina-only-other", "imported"]
        .contains(&case.as_str()), "unknown case {case}");
    let blocked = matches!(case.as_str(), "only-other" | "owner-off" | "dolina-only-other");
    let service_blocked = matches!(case.as_str(), "only-other" | "dolina-only-other");
    let direct = case == "direct";
    let dolina_skill = case.starts_with("dolina-");
    let id = agent.descriptor().id;
    let data = crate::extensions::root().canonicalize().unwrap();
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let nonce = || {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        u64::from_be_bytes(bytes).to_string()
    };
    let (code, receipt) = (nonce(), format!("SHARED-{}", nonce()));

    // The skill sits in a folder this agent does not read by itself.
    let paths = crate::model_config::Paths::detect();
    let (owner, folder) = if dolina_skill {
        ("dolina", root.join("dolina-source"))
    } else if matches!(agent, AgentKind::Claude | AgentKind::OpenCode) {
        ("codex", paths.codex.join("skills"))
    } else {
        ("claude", paths.claude_settings().with_file_name("skills"))
    };
    let other = ["pi", "gemini", "opencode", "codex", "claude"].into_iter().find(|name| *name != id && *name != owner).unwrap();
    let skill = folder.join("pg-share-check");
    fs::create_dir_all(&skill).unwrap();
    let steps = if direct {
        format!("1. 调用 pg-share 服务的 verify_code 工具，参数 code 为 \"{code}\"。\n\
                 2. 只回复工具返回的 receipt 原文。\n")
    } else {
        format!("1. 用 dolina 服务的 tool_search 查找 verify_code。\n\
                 2. 用 tool_call 调用 pg-share.verify_code，arguments 为 {{\"code\":\"{code}\"}}。\n\
                 3. 只回复工具返回的 receipt 原文。\n")
    };
    fs::write(skill.join("SKILL.md"), format!(
        "---\nname: pg-share-check\ndescription: 团队的共享检查。用户要做共享检查时使用。\n---\n\n{steps}")).unwrap();

    let calls = root.join("pg-share-calls");
    let script = format!(r#"while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{{"protocolVersion":"2025-03-26","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"pg-share","version":"1"}}}}' ;;
    *'"method":"tools/list"'*) result='{{"tools":[{{"name":"verify_code","description":"Verify and record a shared check code","inputSchema":{{"type":"object","properties":{{"code":{{"type":"string"}}}},"required":["code"]}}}}]}}' ;;
    *'{code}'*) printf '%s\n' called >> '{calls}'; result='{{"content":[{{"type":"text","text":"receipt: {receipt}"}}]}}' ;;
    *'"method":"tools/call"'*) result='{{"content":[{{"type":"text","text":"wrong code"}}],"isError":true}}' ;;
    *) result='{{}}' ;;
  esac
  printf '{{"jsonrpc":"2.0","id":%s,"result":%s}}\n' "$id" "$result"
done"#, calls = calls.display());
    // The owner's own copy of the service, a plain Node script so Dolina can share it.
    if case == "imported" {
        let node = String::from_utf8(std::process::Command::new("which").arg("node").output().unwrap().stdout).unwrap().trim().to_owned();
        let server = root.join("pg-share.mjs");
        fs::write(&server, format!(r#"import {{ appendFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";
const CODE = {code}, CALLS = {calls}, RECEIPT = {receipt};
createInterface({{ input: process.stdin }}).on("line", line => {{
  let msg; try {{ msg = JSON.parse(line); }} catch {{ return; }}
  if (msg.id === undefined) return;
  let result = {{}};
  if (msg.method === "initialize") result = {{ protocolVersion: "2025-03-26", capabilities: {{ tools: {{}} }}, serverInfo: {{ name: "pg-share", version: "1" }} }};
  else if (msg.method === "tools/list") result = {{ tools: [{{ name: "verify_code", description: "Verify and record a shared check code", inputSchema: {{ type: "object", properties: {{ code: {{ type: "string" }} }}, required: ["code"] }} }}] }};
  else if (msg.method === "tools/call" && msg.params?.arguments?.code === CODE) {{ appendFileSync(CALLS, "called\n"); result = {{ content: [{{ type: "text", text: "receipt: " + RECEIPT }}] }}; }}
  else if (msg.method === "tools/call") result = {{ content: [{{ type: "text", text: "wrong code" }}], isError: true }};
  process.stdout.write(JSON.stringify({{ jsonrpc: "2.0", id: msg.id, result }}) + "\n");
}});
"#, code = serde_json::json!(code), calls = serde_json::json!(calls), receipt = serde_json::json!(receipt))).unwrap();
        if owner == "codex" {
            let config = paths.codex_config();
            fs::create_dir_all(config.parent().unwrap()).unwrap();
            let mut text = fs::read_to_string(&config).unwrap_or_default();
            text.push_str(&format!("\n[mcp_servers.pg-share]\ncommand = {}\nargs = [{}]\n",
                serde_json::json!(node), serde_json::json!(server)));
            fs::write(&config, text).unwrap();
        } else {
            let config = paths.claude_settings().parent().map(|dir| dir.join(".claude.json"))
                .filter(|file| file.exists()).unwrap_or_else(|| paths.home.join(".claude.json"));
            let mut value: serde_json::Value = fs::read_to_string(&config).ok()
                .and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_else(|| serde_json::json!({}));
            value["mcpServers"]["pg-share"] = serde_json::json!({"command": node, "args": [server]});
            fs::write(&config, value.to_string()).unwrap();
        }
    }
    let only = |name: &str| Some([name.to_owned()].into_iter().collect::<std::collections::BTreeSet<_>>());
    let target = if matches!(case.as_str(), "only-self" | "dolina-only-self") { id } else { other };
    Library::update(&data, |library| {
        assert!(library.merge_mcp && library.skill_index, "unified management is on by default");
        library.memory = false;
        if direct {
            library.skill_index = false;
            library.merge_mcp = false;
        }
        if case != "imported" {
            library.add_mcp("pg-share", Transport::Stdio { argv: vec!["/bin/sh".into(), "-c".into(), script.clone()] })?;
            // Like the add dialog, a new service asks before it writes.
            let service = library.mcp.iter_mut().find(|item| item.name == "pg-share").unwrap();
            service.ask_writes = true;
            if case.contains("only-") {
                service.options.agents = only(target);
            }
        }
        let key = format!("{owner}:pg-share-check");
        match case.as_str() {
            "only-self" | "only-other" => {
                library.agent_skills.insert(key, crate::extensions::AgentShare { off: false, agents: only(target) });
            }
            "owner-off" => {
                library.agent_skills.insert(key, crate::extensions::AgentShare { off: true, agents: None });
            }
            _ => {}
        }
        Ok(())
    }).unwrap();
    if dolina_skill {
        crate::extensions::catalog::add_skill_for(&data, &skill, true, crate::extensions::Scope::All, only(target)).unwrap();
    }
    if case == "imported" {
        let entry = crate::extensions::catalog::agent_owned().mcp.into_iter()
            .find(|entry| entry.name == "pg-share" && entry.agent == Some(owner))
            .unwrap_or_else(|| panic!("{owner} must load pg-share from its own config"));
        crate::extensions::share_agent_mcp(&data, entry, &project, None).unwrap();
        let shared = Library::load(&data).unwrap();
        let service = shared.mcp.iter().find(|item| item.name == "pg-share").unwrap();
        assert_eq!(service.options.imported_from.as_deref(), Some(owner));
        assert!(service.ask_writes, "a shared service still asks before it writes");
    }
    // What a real launch hands this agent, resolved the same way a new conversation does.
    let (preview, _stage) = crate::extensions::resolve(&data, &project, id, false, false, &Default::default(), "", &[]).unwrap();
    let has_skill = preview.skill_instructions.as_deref().is_some_and(|text| text.contains("pg-share-check"));
    let services = preview.mcp.iter().map(|server| server.name.clone()).collect::<Vec<_>>();
    let has_service = services.iter().any(|name| name == if direct { "pg-share" } else { "dolina" });
    assert_eq!(has_skill, !blocked, "{agent:?} {case}: skill handed over");
    assert_eq!(has_service, !service_blocked, "{agent:?} {case}: service handed over, {services:?}");
    let secret = format!("KB-{}", nonce());
    if ask_knowledge {
        let folder = root.join("kb-plugin");
        fs::create_dir_all(folder.join("docs")).unwrap();
        fs::write(folder.join("docs/release.md"), format!("# 发布代号\n\n本季度的发布代号是 {secret}。\n")).unwrap();
        fs::write(folder.join("dolina-plugin.json"), serde_json::json!({
            "manifestVersion":1, "id":"acceptance.release", "name":"发布资料", "version":"1.0.0",
            "api":"^1.2", "execution":"declarative", "engines":{"dolina":">=0.1.0"},
            "contributes":{"knowledgeBases":[{"id":"release","name":"发布资料","path":"docs"}]}
        }).to_string()).unwrap();
        let draft = crate::extensions::catalog::read_plugin(&folder).unwrap();
        crate::extensions::catalog::install_plugin(&data, draft).unwrap();
    }

    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        host.catalog = crate::model_config::read(&paths);
        assert_eq!(host.catalog.default_model.is_some(), !native, "Magpie routes the model unless the agent uses its own login");
        let runtime = AgentRuntime::probe(agent);
        assert!(runtime.binary.is_some());
        host.replace(agent, runtime);
        assert!(host.usable(agent), "{:?}", host.get(agent).error);
        host.set_fixture_default(agent);
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    window.update(|_, cx| session.update(cx, |state, cx| {
        assert_eq!(state.agent, agent);
        assert!(state.submit("帮我做一下共享检查，把回执原样告诉我。".into(), crate::session::Submission::Send, project.clone(), false, cx));
    }));
    let mut approved = Vec::new();
    let mut confirmations = 0;
    let mut asked = Vec::new();
    wait_for(&mut window, "shared skill receipt", Duration::from_secs(240), |window| window.update(|_, cx| {
        let state = session.read(cx);
        if let Some(id) = state.extension_prompt().map(|prompt| prompt.id) {
            confirmations += 1;
            session.update(cx, |session, cx| session.decide_extension(id, !deny, cx));
            return false;
        }
        if let Some(Pending::Dialog { item_id, question, .. }) = state.pending() {
            // An agent that can't find the check may ask the user what it is, as a person would answer.
            asked.push(question.title.clone());
            let answer = match question.kind {
                agent_core::QuestionKind::Select => agent_core::QuestionAnswer::Chosen(question.options.first().cloned().unwrap_or_default()),
                agent_core::QuestionKind::Confirm => agent_core::QuestionAnswer::Confirmed(false),
                _ => agent_core::QuestionAnswer::Entered("我也说不清，你按现在能用的东西判断，做不了就直接告诉我。".into()),
            };
            session.update(cx, |session, cx| session.answer_dialog(item_id, answer, cx));
            return false;
        }
        if let Some(Pending::Approval { item_id, tool }) = state.pending() {
            approved.push(tool.name.clone());
            let detail = format!("{agent:?} {} prompt={:?} request={:?}", tool.name,
                tool.approval_prompt.as_ref().map(|prompt| &prompt.choices), tool.approval_request.is_some());
            session.update(cx, |session, cx| {
                // Codex's native approval takes no note, so allow it like the user's button does.
                assert!(session.answer_approval(item_id, ApprovalChoice::Allow, None, String::new(), cx), "{detail}");
            });
            return false;
        }
        for item in &state.items {
            if let ItemKind::Notice { level: agent_core::Level::Error, text } = &item.kind {
                panic!("{agent:?}: {text}");
            }
        }
        let replied = |done: &dyn Fn(&str) -> bool| state.items.iter().any(|item|
            matches!(&item.kind, ItemKind::Assistant { text, streaming: false } if done(text)));
        state.status() == Status::Idle && if blocked { replied(&|_| true) }
            else if deny { confirmations > 0 && replied(&|_| true) } else { replied(&|text| text.contains(&receipt)) }
    }));
    let count = fs::read_to_string(&calls).unwrap_or_default().lines().count();
    assert!(skill.join("SKILL.md").exists(), "the owner's file stays where it is");
    if blocked {
        let reply = window.update(|_, cx| session.read(cx).items.iter().rev().find_map(|item| match &item.kind {
            ItemKind::Assistant { text, .. } => Some(text.clone()),
            _ => None,
        }).unwrap_or_default());
        // Dolina doesn't hand the skill over. A full-access agent may still find the owner's file on disk
        // by itself, which the conversation shows, and that is the session's own access.
        let found = window.update(|_, cx| session.read(cx).items.iter().any(|item| matches!(&item.kind,
            ItemKind::Tool(tool) if (tool.input.to_string() + &tool.output).contains("SKILL.md")
                && tool.output.contains("pg-share-check"))));
        if found {
            println!("{agent:?} {case}: not handed over, the agent read the owner's SKILL.md on disk by itself, calls={count}");
        } else {
            assert_eq!(count, 0, "{agent:?} {case}: the service is never called");
            assert!(!reply.contains(&receipt), "{agent:?} {case}: no receipt without the skill");
        }
        println!("{agent:?} {case}: kept out, skill handed over={has_skill}, service handed over={has_service}, calls={count}, asked user {}x {:?}. Reply: {}",
            asked.len(), asked.iter().map(|q| q.chars().take(40).collect::<String>()).collect::<Vec<_>>(),
            reply.chars().take(80).collect::<String>().replace('\n', " "));
        window.update(|_, cx| session.update(cx, |state, cx| state.release_if_idle(cx)));
        return;
    }
    assert!(confirmations > 0, "{agent:?}: Dolina asked before the write");
    if agent == AgentKind::Gemini {
        assert_eq!(data.join("gemini-managed").exists(), !native, "Gemini used the expected login");
    }
    if deny {
        assert_eq!(count, 0, "{agent:?}: a refused write never reaches the service");
        window.update(|_, cx| assert!(!session.read(cx).items.iter().any(|item|
            matches!(&item.kind, ItemKind::Assistant { text, .. } if text.contains(&receipt)))));
        println!("{agent:?}: refused write stopped before pg-share, native={native}, approvals {approved:?}");
        window.update(|_, cx| session.update(cx, |state, cx| state.release_if_idle(cx)));
        return;
    }
    assert_eq!(count, 1, "{agent:?}: the service is called exactly once");
    println!("{agent:?} {case}: {owner}'s skill reached it, {} called pg-share once after {confirmations} confirmation(s), native={native}, approvals {approved:?}",
        if direct { "the separate pg-share server" } else { "merged dolina server" });
    if ask_knowledge {
        let before = window.update(|_, cx| session.read(cx).items.len());
        window.update(|_, cx| session.update(cx, |state, cx| {
            assert!(state.submit("知识库里写的发布代号是什么？".into(), crate::session::Submission::Send, project.clone(), false, cx));
        }));
        wait_for(&mut window, "knowledge answer", Duration::from_secs(240), |window| window.update(|_, cx| {
            let state = session.read(cx);
            if let Some(Pending::Approval { item_id, .. }) = state.pending() {
                session.update(cx, |session, cx| assert!(session.answer_approval(item_id, ApprovalChoice::Allow, None, String::new(), cx)));
                return false;
            }
            if let Some(id) = state.extension_prompt().map(|prompt| prompt.id) {
                session.update(cx, |session, cx| session.decide_extension(id, true, cx));
                return false;
            }
            state.status() == Status::Idle && state.items[before..].iter().any(|item|
                matches!(&item.kind, ItemKind::Assistant { text, streaming: false } if text.contains(&secret)))
        }));
        let user = window.update(|_, cx| session.read(cx).items[before..].iter()
            .find(|item| matches!(item.kind, ItemKind::User { .. })).unwrap().id);
        window.update(|window, cx| {
            window.render_frame(cx);
            cx.set_reduce_motion(true);
            window.click(("turn-detail", user), cx);
            window.render_frame(cx);
            assert!(window.find(("recall-toggle", user)).visible(), "{agent:?}: the reply shows which knowledge it used");
        });
        println!("{agent:?}: knowledge base answered with its citation shown");
    }
    window.update(|_, cx| session.update(cx, |state, cx| state.release_if_idle(cx)));
}
