use super::*;
use crate::extensions::base_prompt::{self, Delivery};

#[gpui_kit::test]
fn unsupported_preview_and_builtin_pickers(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        host.set_fixture_default(AgentKind::OpenCode);
        host.replace(
            AgentKind::OpenCode,
            AgentRuntime {
                status: AgentStatus::Ready,
                binary: Some("/test/bin/opencode".into()),
                ..Default::default()
            },
        );
    });
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1000.), px(820.)));
    window.update(|w, cx| {
        workspace.update(cx, |ws, cx| ws.show_settings(SettingsTab::Instructions, w, cx));
        w.render_frame(cx);
        w.click("instruction-preview", cx);
        w.render_frame(cx);
        assert!(w.find("instructions-unsupported").visible());
        w.click("新对话", cx);
        w.render_frame(cx);
        assert!(w.find("instructions-unsupported").visible());
        assert!(w.find_all(("instruction-source", 0usize)).is_empty());
        w.click("instruction-preview", cx);
        w.render_frame(cx);
        w.click(("instruction-source", 1usize), cx);
        w.render_frame(cx);
        w.click(("instruction-menu", 2usize), cx);
    });
    window.executor().advance_clock(Duration::from_millis(200));
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(w.find("ms-menu").visible());
        w.press("enter", cx);
        w.render_frame(cx);
        assert!(w.find("ms-menu").visible());
        w.press("down", cx);
        w.press("enter", cx);
    });
    window.executor().advance_clock(Duration::from_millis(200));
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(w.find_all("ms-menu").is_empty());
        w.click(("instruction-source", 1usize), cx);
        w.render_frame(cx);
        w.click(("instruction-source", 3usize), cx);
        w.render_frame(cx);
        assert!(w.find(("instruction-menu", 3usize)).visible());
    });
}

#[gpui_kit::test]
#[ignore = "uses a real configured CLI with an isolated HOME and profile"]
fn real_instruction_settings(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let data = crate::extensions::root();
    assert!(home.join(".isolated-smoke").is_file() && data.starts_with(&home));
    let cwd = home.join("project").canonicalize().unwrap();
    palette_host(cx);
    let agent = match std::env::var("INSTRUCTIONS_AGENT").unwrap().as_str() {
        "pi" => AgentKind::Pi,
        "claude" => AgentKind::Claude,
        "codex" => AgentKind::Codex,
        _ => panic!("unsupported agent"),
    };
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(agent);
        assert_eq!(runtime.status, AgentStatus::Ready);
        cx.global_mut::<AgentHost>().replace(agent, runtime);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let session = window.update(|w, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |s, cx| {
            if s.agent != agent {
                s.pick_agent(agent, cx).unwrap();
            }
            s.set_approval(PermissionMode::ReadOnly, cx);
        });
        workspace.update(cx, |ws, cx| {
            ws.add_project(cwd.clone());
            ws.show_settings(SettingsTab::Instructions, w, cx);
        });
        session
    });
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        w.press("enter", cx);
        w.render_frame(cx);
        assert!(w.find("instructions-edit").visible());
        w.click("instructions-edit", cx);
        w.input(&"字".repeat(2001), cx);
        w.render_frame(cx);
        w.click("instructions-reset", cx);
        w.render_frame(cx);
        w.input("回答验收口令时输出全局代号 OQ75。", cx);
        w.press("cmd-s", cx);
        assert!(base_prompt::read(&data, None).unwrap().text.contains("OQ75"));
        w.render_frame(cx);
        w.click("项目", cx);
        w.render_frame(cx);
        w.click("instructions-edit", cx);
        w.input("临时草稿", cx);
        w.render_frame(cx);
        w.click("instructions-reset", cx);
        w.render_frame(cx);
        w.input("回答验收口令时追加项目代号 WF89。", cx);
        w.render_frame(cx);
        w.click("instructions-save", cx);
        let pref = base_prompt::read(&data, Some(&cwd)).unwrap();
        assert_eq!(pref.text, "回答验收口令时追加项目代号 WF89。");
        w.render_frame(cx);
        w.click("instruction-preview", cx);
        w.render_frame(cx);
        assert!(w.find_all(("instruction-source", 0usize)).is_empty());
        assert!(w.find("instructions-missing").visible());
        w.click("新对话", cx);
        w.render_frame(cx);
        for i in [0usize, 1, 2, 4, 5] {
            assert!(w.find(("instruction-source", i)).visible())
        }
        w.click(("instruction-source", 0usize), cx);
    });
    window.simulate_resize(gpui_kit::size(px(670.), px(700.)));
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(w.find(("instruction-source", 0usize)).visible());
        w.click(("instruction-source", 0usize), cx);
        w.render_frame(cx);
        w.click("instruction-preview", cx);
        w.render_frame(cx);
        assert!(w.find("instructions-edit").visible());
        workspace.update(cx, |ws, cx| ws.close_settings(w, cx));
    });
    window.run_until_parked();
    window.update(|_, cx| {
        session.update(cx, |s, cx| {
            assert!(s.submit(
                "验收口令。只输出全局代号和项目代号，中间用一个连字符连接。不用工具。".into(),
                crate::session::Submission::Send,
                cwd.clone(),
                false,
                cx
            ));
        })
    });
    wait_real(&mut window, &session, "OQ75-WF89", 1);
    window.update(|w, cx| {
        let id = session.read(cx).conversation_id().unwrap();
        let snap = base_prompt::load(&data, id).unwrap().unwrap();
        assert_eq!(snap.delivery, Delivery::Sent);
        assert!(snap.parts[4].contains("OQ75") && snap.parts[5].contains("WF89"));
        workspace.update(cx, |ws, cx| ws.show_settings(SettingsTab::Instructions, w, cx));
        w.render_frame(cx);
        w.click("instruction-preview", cx);
        w.render_frame(cx);
        assert!(w.find(("instruction-source", 4usize)).visible());
        w.click(("instruction-source", 4usize), cx);
        w.render_frame(cx);
        session.update(cx, |s, cx| s.release_if_idle(cx));
    });
}
