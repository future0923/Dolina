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

fn palette_host(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        cx.set_global(AgentHost::fixture());
    });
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
        window.press("enter", cx);
        assert_eq!(workspace.read(cx).panes.len(), 1);
        window.press("down", cx);
        window.press("enter", cx);
    });
    window.run_until_parked();
    window.update(|_, cx| assert_eq!(workspace.read(cx).panes.len(), 2));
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
