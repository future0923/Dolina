use super::*;
use crate::host::AgentStatus;
use agent_core::{Effort, ModelInfo, PermissionMode};
use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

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
        for agent in AgentKind::ALL {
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
        assert_eq!(s.read(cx).mode(), PermissionMode::AcceptEdits);

        window.click("agent-picker", cx);
        window.press("enter", cx);
        assert_eq!(s.read(cx).agent, AgentKind::Pi);
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
        assert_eq!(s.read(cx).agent, AgentKind::Codex);
        assert_eq!(s.read(cx).model(cx).unwrap().id, "codex-model");
        assert_eq!(s.read(cx).mode(), PermissionMode::AcceptEdits);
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
        for agent in AgentKind::ALL {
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

fn fixture_window(cx: &TestAppContext, cwd: &Path) -> (VisualTestContext, Entity<Workspace>) {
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

fn open_code_host(cx: &mut TestAppContext, status: AgentStatus) {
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
fn open_code_gate_keeps_the_draft_and_settings_show_the_fix(cx: &mut TestAppContext) {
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
        assert!(view.focused_session(cx).unwrap().read(cx).gate);
        assert!(!view.focused_session(cx).unwrap().read(cx).has_history());
        assert_eq!(view.panes[0].read(cx).draft_text_for_test(cx), "草稿不会发送");
        assert!(window.find("gate-recheck").visible());
        let runtime = cx.global_mut::<AgentHost>();
        runtime.replace(AgentKind::OpenCode, AgentRuntime {
            status: AgentStatus::Outdated, binary: Some("/test/opencode".into()), version: Some("1.14.0".into()), ..Default::default()
        });
        window.press("cmd-,", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("run-agent-fix").visible());
        assert!(window.find("copy-agent-fix").visible());
        assert!(workspace.read(cx).settings_focus.is_focused(window));
    });
}

#[gpui_kit::test]
fn open_code_slash_selection_fills_but_does_not_send(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    open_code_host(cx, AgentStatus::Ready);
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
        window.press("down", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|window, cx| {
        assert_eq!(workspace.read(cx).panes[0].read(cx).draft_text_for_test(cx), "/review ");
        assert!(!workspace.read(cx).focused_session(cx).unwrap().read(cx).has_history());
        window.render_frame(cx);
        assert!(window.try_find("slash-command-menu").is_none());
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

/// Run explicitly with copied, configured provider homes and a fresh
/// PEREGRINE_DATA_DIR. This exercises the real Session and workspace in
/// GPUI's headless platform, not the native macOS renderer.
#[gpui_kit::test]
#[ignore = "requires real model credentials in isolated provider homes"]
fn real_models_resume_in_same_project(cx: &mut TestAppContext) {
    // Stdout workers wake GPUI from real threads in this opt-in test.
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("PEREGRINE_PHASE3_REAL_QA").unwrap())
        .canonicalize()
        .unwrap();
    let data = PathBuf::from(std::env::var_os("PEREGRINE_DATA_DIR").unwrap())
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
        for agent in AgentKind::ALL {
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
                s.set_approval(PermissionMode::ReadOnly, cx);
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
            session.update(cx, |s, cx| s.set_approval(PermissionMode::ReadOnly, cx));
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
    let cwd = PathBuf::from(std::env::var_os("PEREGRINE_PHASE3_APPROVAL_QA").unwrap())
        .canonicalize()
        .unwrap();
    for name in [
        "PEREGRINE_DATA_DIR",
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
        for agent in AgentKind::ALL {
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
    let (mut window, workspace) = fixture_window(cx, &cwd);
    for agent in AgentKind::ALL {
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
            window.press("tab", cx);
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
    }
}
