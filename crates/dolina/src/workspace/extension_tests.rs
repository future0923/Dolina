use super::*;
use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

#[gpui_kit::test]
#[ignore = "requires a fresh isolated DOLINA_DATA_DIR, no model"]
fn composer_plugin_entries_follow_consent_width_and_voice_switch(cx: &mut TestAppContext) {
    use crate::extensions::{Library, catalog, root};
    let data = root().canonicalize().unwrap();
    assert!(data.starts_with("/private/tmp") || data.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    assert!(Library::load(&data).unwrap().plugins.is_empty());
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/screenshot");
    let fixture = tempfile::tempdir().unwrap();
    catalog::copy_tree(&source, fixture.path()).unwrap();
    let manifest = fixture.path().join("dolina-plugin.json");
    let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    // This synthetic worker only returns in-memory data and never invokes screencapture.
    config["capabilities"] = serde_json::json!([]);
    config["contributes"]["views"].as_array_mut().unwrap().push(serde_json::json!({
        "id":"sample","title":"选测试附件…","surface":"composerSource"
    }));
    std::fs::write(manifest, config.to_string()).unwrap();
    std::fs::write(fixture.path().join("main.mjs"), r#"import {serve} from "./sdk.mjs";
        serve({composerActions:{capture:{run:() => ({
            kind:"file",name:"capture.txt",data:Buffer.from("synthetic capture").toString("base64")
        })},sample:{
            list:() => [{id:"sample",title:"测试附件"}],
            select:(id) => ({kind:"text",text:id})
        }}});"#).unwrap();
    let mut draft = catalog::plugin_source(fixture.path().to_str().unwrap()).unwrap();
    catalog::prepare_worker_review(&data, &mut draft).unwrap();
    catalog::install_reviewed_worker(&data, draft, Default::default()).unwrap();
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new())))
        }).unwrap()
    });
    let capture = "composer-plugin-example.screenshot-capture";
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui_kit::size(px(1280.), px(760.)));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("mic").visible());
        assert!(window.try_find(capture).is_none_or(|node| !node.visible()));
        let plugin = Library::load(&data).unwrap().plugins.remove(0);
        let view = plugin.worker.as_ref().unwrap().manifest.contributes.views[0].clone();
        catalog::set_worker_page(&data, &plugin, &view, true).unwrap();
        let plugin = Library::load(&data).unwrap().plugins.remove(0);
        let view = plugin.worker.as_ref().unwrap().manifest.contributes.views[1].clone();
        catalog::set_worker_page(&data, &plugin, &view, true).unwrap();
        workspace.update(cx, |_, cx| cx.notify());
        window.render_frame(cx);
        assert!(window.find(capture).visible());
        let pane = workspace.read(cx).panes[0].clone();
        pane.update(cx, |pane, cx| pane.restore_draft("保留原有草稿", window, cx));
        window.click(capture, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        let pane = workspace.read(cx).panes[0].read(cx);
        let session = pane.active_session().unwrap().read(cx);
        assert_eq!(pane.draft_text_for_test(cx), "保留原有草稿");
        assert_eq!(session.draft_attachments.iter().map(|file| file.name()).collect::<Vec<_>>(), ["capture.txt"]);
        assert!(session.items.is_empty(), "plugin does not send or queue a message");
        window.click("attach", cx);
        window.press("up", cx);
        window.press("up", cx);
        window.press("enter", cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("composer-source-picker").visible());
        window.press("enter", cx);
        assert!(window.find("composer-source-picker").visible(), "bare Enter does not choose");
        window.press("down", cx);
        window.press("enter", cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        let pane = workspace.read(cx).panes[0].read(cx);
        assert_eq!(pane.draft_text_for_test(cx), "保留原有草稿\nsample");
        assert!(pane.active_session().unwrap().read(cx).items.is_empty());
    });
    visual.simulate_resize(gpui_kit::size(px(450.), px(760.)));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(capture).is_none_or(|node| !node.visible()));
        assert!(window.try_find("mic").is_none_or(|node| !node.visible()));
        let plugin = Library::load(&data).unwrap().plugins.remove(0);
        let view = plugin.worker.as_ref().unwrap().manifest.contributes.views[0].clone();
        catalog::set_worker_page(&data, &plugin, &view, false).unwrap();
        let voice = crate::plugins::composer_toolbar(&data).into_iter().find(|action| action.id == "mic").unwrap();
        assert_eq!(voice.title, "语音输入");
        let (voice, _) = crate::plugins::plugins(&data).into_iter().find(|(manifest, _)| manifest.name == "语音输入").unwrap();
        crate::plugins::set_enabled(&data, voice.id, false).unwrap();
        workspace.update(cx, |_, cx| cx.notify());
    });
    visual.simulate_resize(gpui_kit::size(px(1280.), px(760.)));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(capture).is_none_or(|node| !node.visible()));
        assert!(window.try_find("mic").is_none_or(|node| !node.visible()));
        let session = workspace.read(cx).focused_session(cx).unwrap();
        assert_eq!(session.read(cx).draft_attachments[0].name(), "capture.txt");
    });
}

#[gpui_kit::test]
#[ignore = "requires a fresh isolated DOLINA_DATA_DIR"]
fn declarative_plugin_palette_shortcut_and_settings(cx: &mut TestAppContext) {
    use crate::extensions::{Library, catalog, root};
    let data = root().canonicalize().unwrap();
    assert!(data.starts_with(std::env::temp_dir().canonicalize().unwrap()) || data.starts_with("/private/tmp"));
    assert!(Library::load(&data).unwrap().plugins.is_empty());
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/release-kit");
    catalog::install_plugin(&data, catalog::read_plugin(&source).unwrap()).unwrap();
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new())))
        }).unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui_kit::size(px(1100.), px(760.)));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        let pane = workspace.read(cx).panes[0].clone();
        pane.update(cx, |pane, cx| pane.restore_draft("保留已有说明", window, cx));
        window.press(if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-k" }, cx);
        window.render_frame(cx);
        assert!(window.find("command-palette").visible());
        window.press("enter", cx);
        assert_eq!(pane.read(cx).draft_text_for_test(cx), "保留已有说明");
        window.press("shift-tab", cx);
        window.press("enter", cx);
        assert_eq!(pane.read(cx).draft_text_for_test(cx), "/release-check 保留已有说明");
        assert!(pane.read(cx).active_session().unwrap().read(cx).items.is_empty());

        workspace.update(cx, |workspace, cx| workspace.new_chat(Some(project.path().into()), window, cx));
        window.render_frame(cx);
        window.press(if cfg!(target_os = "macos") { "cmd-shift-l" } else { "ctrl-shift-l" }, cx);
        assert_eq!(pane.read(cx).draft_text_for_test(cx), "/release-check ");
        assert!(pane.read(cx).active_session().unwrap().read(cx).items.is_empty());
    });
    visual.executor().advance_clock(Duration::from_millis(180));
    visual.run_until_parked();
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.show_settings(SettingsTab::Plugins, window, cx));
        window.render_frame(cx);
        window.click("plugin-settings-example.release-kit", cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("declarative-plugin-settings").visible());
        window.press("enter", cx);
        assert!(window.has_active_dialog(cx));
        assert!(Library::load(&data).unwrap().plugin_settings.is_empty());
        window.press("escape", cx);
        assert!(!window.has_active_dialog(cx));
        let plugin = Library::load(&data).unwrap().plugins.remove(0);
        catalog::uninstall_plugin(&data, &plugin).unwrap();
        workspace.update(cx, |workspace, cx| workspace.close_settings(window, cx));
        window.render_frame(cx);
        // The already-inserted command is not reinterpreted as a native/plain message on Enter.
        let pane = workspace.read(cx).panes[0].clone();
        pane.update(cx, |pane, cx| pane.focus_input(window, cx));
        window.press("enter", cx);
        assert!(pane.read(cx).active_session().unwrap().read(cx).items.is_empty());
        assert_eq!(pane.read(cx).draft_text_for_test(cx), "/release-check ");
    });
}

#[gpui_kit::test]
#[ignore = "requires a fresh isolated DOLINA_DATA_DIR"]
fn group_extensions_popup_is_keyboard_safe_and_room_scoped(cx: &mut TestAppContext) {
    use crate::extensions::{Library, Transport, root};

    let data = root().canonicalize().unwrap();
    assert!(data.starts_with(std::env::temp_dir().canonicalize().unwrap())
        || data.starts_with("/private/tmp"));
    assert!(Library::load(&data).unwrap().mcp.is_empty());
    Library::update(&data, |library| {
        library.add_mcp("group-qa", Transport::Stdio { argv: vec!["/usr/bin/false".into()] })
    }).unwrap();
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new())))
        }).unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui_kit::size(px(1100.), px(760.)));
    let room = visual.update(|_, cx| {
        let room = workspace.read(cx).focused_session(cx).unwrap();
        room.update(cx, |room, cx| {
            let mut group = crate::group::Group::empty();
            group.entries.push(crate::group::Entry::User { id: 1, text: "验收群聊".into(), count: 2 });
            room.group = Some(group);
            room.sync_group_rows(false, cx);
            cx.notify();
        });
        room
    });
    visual.run_until_parked();
    for width in [1100., 720.] {
        visual.simulate_resize(gpui_kit::size(px(width), px(760.)));
        visual.update(|window, cx| {
            window.render_frame(cx);
            let trigger = window.find("group-extensions-trigger");
            assert!(trigger.visible(), "trigger at {width}: {:?}, panel: {}",
                trigger.bounds(), window.try_find("group-extensions-panel").is_some());
            window.click("group-extensions-trigger", cx);
        });
        visual.executor().advance_clock(std::time::Duration::from_millis(180));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("group-extensions-panel").visible());
            assert!(window.find("group-extension-mcp-group-qa").visible());
            window.press("enter", cx);
            assert!(room.read(cx).extension_overrides.group_mcp_on.is_empty());
            window.press("tab", cx);
            window.press("space", cx);
            assert!(room.read(cx).extension_overrides.group_mcp_on.contains_key("group-qa"));
            assert!(room.read(cx).group.as_ref().unwrap().extension_snapshot.group_mcp_on.is_empty());
            window.render_frame(cx);
            window.click("group-extension-mcp-group-qa", cx);
            assert!(room.read(cx).extension_overrides.group_mcp_on.is_empty());
            window.press("escape", cx);
            assert!(window.try_find("group-extensions-panel").is_none(), "Escape closes the group popup at {width}");
        });
        visual.run_until_parked();
    }
    visual.update(|window, cx| {
        window.render_frame(cx);
        window.click("group-extensions-trigger", cx);
    });
    visual.executor().advance_clock(std::time::Duration::from_millis(180));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        window.click("group-extension-mcp-group-qa", cx);
        window.press("escape", cx);
        workspace.update(cx, |workspace, cx| workspace.new_chat(Some(project.path().into()), window, cx));
        let other = workspace.read(cx).focused_session(cx).unwrap();
        assert_ne!(room, other);
        other.update(cx, |other, cx| {
            other.group = Some(crate::group::Group::empty());
            cx.notify();
        });
        assert!(other.read(cx).extension_overrides.group_mcp_on.is_empty());
        assert!(room.read(cx).extension_overrides.group_mcp_on.contains_key("group-qa"));
        assert!(Library::load(&data).unwrap().mcp[0].on);
    });
}

#[gpui_kit::test]
fn extensions_pages_fit_and_dialog_enter_does_not_confirm(cx: &mut TestAppContext) {
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new()))
            })
        })
        .unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    for width in [1440., 900.] {
        visual.simulate_resize(gpui_kit::size(px(width), px(620.)));
        for (tab, button) in [
            (SettingsTab::Plugins, "add-plugin"),
            (SettingsTab::Mcp, "hub-add-mcp"),
            (SettingsTab::Skills, "hub-add-skill"),
            (SettingsTab::Knowledge, "add-knowledge"),
            (SettingsTab::Memory, "km-new"),
        ] {
            visual.update(|window, cx| {
                workspace.update(cx, |workspace, cx| workspace.show_settings(tab, window, cx));
                window.render_frame(cx);
                if tab == SettingsTab::Memory {
                    workspace.read(cx).settings_scroll.scroll_to_bottom();
                    window.render_frame(cx);
                }
                let entry = window.find(button);
                assert!(entry.visible(), "{button} is reachable at {width}px");
                assert!(entry.bounds().origin.x + entry.bounds().size.width <= px(width));
                if tab == SettingsTab::Memory {
                    let stats = window.find("memory-usage-stats");
                    assert!(stats.bounds().size.height > px(0.));
                    assert!(stats.bounds().origin.x + stats.bounds().size.width <= px(width));
                }
                window.click(button, cx);
            });
            visual.run_until_parked();
            if matches!(tab, SettingsTab::Mcp | SettingsTab::Skills) {
                // The add button opens a menu of sources. Nothing is chosen until clicked.
                visual.update(|window, cx| {
                    window.render_frame(cx);
                    assert!(window.find(("session-menu-item", 0usize)).visible());
                    window.press("enter", cx);
                    window.render_frame(cx);
                    assert!(window.try_find(if tab == SettingsTab::Mcp { "mcp-auth-dialog" } else { "extensions-form" }).is_none(),
                        "a bare Enter does not pick a source");
                    window.click(("session-menu-item", if tab == SettingsTab::Mcp { 0usize } else { 2 }), cx);
                });
                visual.run_until_parked();
            }
            visual.update(|window, cx| {
                window.render_frame(cx);
                let form = match tab {
                    SettingsTab::Mcp => "mcp-auth-dialog",
                    SettingsTab::Memory => "km-save",
                    _ => "extensions-form",
                };
                if tab == SettingsTab::Memory {
                    workspace.read(cx).settings_scroll.scroll_to_bottom();
                    window.render_frame(cx);
                }
                assert!(window.find(form).visible());
                if form == "extensions-form" {
                    assert!(window.find("extension-form-submit").visible());
                }
                window.press("enter", cx);
                window.render_frame(cx);
                assert!(window.find(form).visible());
                match tab {
                    SettingsTab::Mcp => window.press("escape", cx),
                    SettingsTab::Memory => window.click("km-cancel", cx),
                    _ => window.click("extension-form-close", cx),
                }
            });
            visual.run_until_parked();
        }
    }
}

#[gpui_kit::test]
fn builtin_plugin_cards_fold_fit_and_ignore_a_bare_enter(cx: &mut TestAppContext) {
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new()))
            })
        })
        .unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let count = crate::plugins::plugins(&crate::extensions::root()).len();
    assert!(count >= 3);
    for width in [1440., 900., 720.] {
        visual.simulate_resize(gpui_kit::size(px(width), px(900.)));
        visual.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.show_settings(SettingsTab::Plugins, window, cx)
            });
            window.render_frame(cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(window.try_find(("builtin-plugin", 0usize)).is_none());
            window.click(("plugin-tab", 1usize), cx);
            window.render_frame(cx);
            for index in 0..count {
                let card = window.find(("builtin-plugin", index));
                assert!(
                    card.bounds().origin.x + card.bounds().size.width <= px(width),
                    "card {index} fits at {width}px"
                );
                let chevron = window.find(("builtin-plugin-chev", index));
                assert!(chevron.bounds().origin.x + chevron.bounds().size.width <= px(width));
                assert!(window.try_find(("builtin-plugin-fold", index)).is_none(), "a bare Enter opens nothing");
            }
            assert_eq!(
                window.try_find(("builtin-plugin-settings", 0usize)).is_some(),
                width > 900.,
                "settings shortcuts only where there is room"
            );
            window.click(("builtin-plugin-chev", 1usize), cx);
        });
        std::thread::sleep(std::time::Duration::from_millis(260));
        visual.update(|window, cx| {
            window.render_frame(cx);
            let fold = window.find(("builtin-plugin-fold", 1usize));
            assert!(fold.visible());
            assert!(fold.bounds().origin.x + fold.bounds().size.width <= px(width));
            window.click(("builtin-plugin-top", 1usize), cx);
        });
        std::thread::sleep(std::time::Duration::from_millis(260));
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("builtin-plugin-fold", 1usize)).is_none(), "clicking the card closes it again");
            window.click(("plugin-tab", 1usize), cx);
            window.render_frame(cx);
            window.press("left", cx);
            window.render_frame(cx);
            assert!(window.try_find(("builtin-plugin", 0usize)).is_none(), "Left returns to installed");
            window.press("right", cx);
            window.render_frame(cx);
            assert!(window.find(("builtin-plugin", 0usize)).visible(), "Right returns to built-in");
            window.click(("plugin-tab", 0usize), cx);
        });
    }
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.click(("plugin-tab", 1usize), cx);
        window.render_frame(cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        let computer = crate::plugins::plugins(&crate::extensions::root())
            .iter()
            .position(|(manifest, _)| manifest.card.check.is_some())
            .unwrap();
        if crate::extensions::computer::driver().is_none() || crate::extensions::computer::needs_grant() == Some(true) {
            assert!(
                window.try_find(("builtin-plugin-fix", computer)).is_some(),
                "the background check offers driver installation or system authorization"
            );
        }
    });
}

#[gpui_kit::test]
#[ignore = "requires a fresh isolated DOLINA_DATA_DIR"]
fn mcp_project_rules_revoke_after_confirmation_and_memory_week_folds(cx: &mut TestAppContext) {
    use crate::extensions::{Library, Mcp, Scope, Transport, mcp_rules::Rule, root};
    let data = root().canonicalize().unwrap();
    assert!(data.starts_with(std::env::temp_dir().canonicalize().unwrap()) || data.starts_with("/private/tmp"));
    let project = tempfile::tempdir().unwrap();
    let server = Mcp {
        name: "notes".into(),
        transport: Transport::Stdio { argv: vec!["/bin/sh".into(), "-c".into(), "exit 0".into()] },
        owner: None, scope: Scope::All, on: true, allowed: Some(vec!["save_note".into()]),
        options: Default::default(), oauth_client: None, secret_name: None, ask_writes: true, blocked: Default::default(), per_session: true,
        idle_minutes: crate::extensions::default_mcp_idle(),
    };
    Library::update(&data, |state| {
        state.mcp.retain(|item| item.name != "notes");
        state.mcp.push(server.clone());
        state.mcp_write_rules.clear();
        state.memory = true;
        Ok(())
    }).unwrap();
    Rule::fixture(project.path(), &server, "save_note").store(&data).unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new())))
        }).unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui_kit::size(px(1100.), px(760.)));
    visual.run_until_parked();
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.show_settings(SettingsTab::Mcp, window, cx));
        window.render_frame(cx);
        let heading = window.find("mcp-project-rules-heading");
        let rule = window.find(("mcp-project-rule", 0usize));
        assert!(heading.visible() && rule.visible());
        assert!(heading.bounds().bottom() <= rule.bounds().top());
        assert!(rule.bounds().right() <= px(1100.));
        window.click(("revoke-project-write", 0usize), cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("extensions-form").visible());
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx), "a bare Enter must not revoke");
        assert_eq!(Library::load(&data).unwrap().mcp_write_rules.len(), 1);
        window.click("extension-form-submit", cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
        assert!(Library::load(&data).unwrap().mcp_write_rules.is_empty());
        assert!(window.try_find("mcp-project-rules-heading").is_none());

        workspace.update(cx, |workspace, cx| workspace.show_settings(SettingsTab::Memory, window, cx));
        window.render_frame(cx);
        assert!(window.find("memory-usage-stats").visible());
        assert!(window.try_find("km-plot").is_none());
        window.click(("km-chart", 0usize), cx);
        window.render_frame(cx);
        assert!(window.find("km-plot").visible());
        window.click(("km-chart", 0usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("km-plot").is_none());
    });
}

#[gpui_kit::test]
#[ignore = "requires an empty isolated DOLINA_DATA_DIR"]
fn mcp_manual_editor_preserves_panel_and_cancel(cx: &mut TestAppContext) {
    use crate::extensions::{Library, Transport, root};
    let data = root();
    std::fs::create_dir_all(&data).unwrap();
    let data = data.canonicalize().unwrap();
    assert!(data.starts_with(std::env::temp_dir().canonicalize().unwrap()) || data.starts_with("/private/tmp"));
    assert!(Library::load(&data).unwrap().mcp.is_empty());
    Library::update(&data, |l| {
        l.add_mcp("editor-qa", Transport::Stdio { argv: vec!["/usr/bin/false".into()] })?;
        let m = l.mcp.last_mut().unwrap();
        m.options.agents = Some(["pi".to_owned()].into());
        m.options.manual = true;
        m.per_session = true;
        m.idle_minutes = 30;
        m.blocked.insert("hidden".into());
        Ok(())
    }).unwrap();
    let initial = Library::load(&data).unwrap().mcp;
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new())))
        }).unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    for (width, height) in [(1440., 900.), (900., 560.)] {
        visual.simulate_resize(gpui_kit::size(px(width), px(height)));
        visual.update(|window, cx| {
            workspace.update(cx, |w, cx| w.show_settings(SettingsTab::Mcp, window, cx));
            window.render_frame(cx);
            assert!(window.find("mcp-edit-editor-qa").visible());
            window.click("mcp-edit-editor-qa", cx);
        });
        visual.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(250));
        visual.update(|window, cx| {
            window.render_frame(cx);
            let bounds = |w: &Window| w.find("mcp-auth-dialog").bounds();
            let expected = bounds(window);
            assert!(expected.top() >= px(0.) && expected.bottom() <= px(height));
            window.press("enter", cx);
            window.render_frame(cx);
            assert_eq!(bounds(window), expected);
            for id in ["mcp-agent-all", "mcp-agent-some"] {
                if window.find(id).visible() {
                    window.click(id, cx);
                    window.render_frame(cx);
                    assert_eq!(bounds(window), expected);
                }
            }
            window.press("escape", cx);
        });
        visual.run_until_parked();
        assert_eq!(Library::load(&data).unwrap().mcp, initial);
    }
}

#[gpui_kit::test]
#[ignore = "requires isolated DOLINA_DATA_DIR and CODEX_HOME with a local HTTP MCP fixture"]
fn mcp_sharing_keeps_panel_and_actions_still(cx: &mut TestAppContext) {
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        let mut host = AgentHost::fixture();
        for agent in AgentKind::BUILTIN {
            host.replace(agent, AgentRuntime {
                binary: Some("/test/bin/agent".into()),
                status: crate::host::AgentStatus::Ready,
                ..Default::default()
            });
        }
        cx.set_global(host);
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new())))
        }).unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    for (width, height) in [(1440., 900.), (900., 560.)] {
        visual.simulate_resize(gpui_kit::size(px(width), px(height)));
        visual.update(|window, cx| {
            workspace.update(cx, |w, cx| w.show_settings(SettingsTab::Mcp, window, cx));
            window.render_frame(cx);
            workspace.read(cx).settings_scroll.scroll_to_bottom();
            window.render_frame(cx);
            window.click("mcp-import-0", cx);
        });
        visual.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(240));
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
            window.render_frame(cx);
            let bounds = |window: &Window| {
                ["share-panel", "share-some", "share-scope-field", "share-confirm"]
                    .map(|id| window.find(id).bounds())
            };
            let initial = bounds(window);
            assert!(initial[0].origin.y >= px(0.));
            assert!(initial[3].origin.y + initial[3].size.height <= px(height));
            for button in ["share-all", "share-some", "share-agent-pi", "share-all", "share-some"] {
                assert!(window.find(button).visible());
                window.click(button, cx);
                window.render_frame(cx);
                assert_eq!(bounds(window), initial, "{width}px after {button}");
            }
            window.press("escape", cx);
        });
        visual.run_until_parked();
    }
}

#[gpui_kit::test]
#[ignore = "fresh isolated DOLINA_DATA_DIR, offline"]
fn plugin_task_inline_reference_is_atomic_and_scope_survives_reopen(cx: &mut TestAppContext) {
    use crate::extensions::{self, Library, catalog, plugin_task, root};
    let data = root().canonicalize().unwrap();
    assert!(data.starts_with(std::env::temp_dir().canonicalize().unwrap()) || data.starts_with("/private/tmp"));
    assert!(Library::load(&data).unwrap().plugins.is_empty());
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/release-kit");
    let fixture = tempfile::tempdir().unwrap();
    catalog::copy_tree(&source, fixture.path()).unwrap();
    let manifest = fixture.path().join("dolina-plugin.json");
    let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    config["name"] = "Test Lab".into();
    config["icon"] = "flask-conical".into();
    config["api"] = "^1.6".into();
    config["contributes"]["mcpServers"] = serde_json::json!({"lab":{"command":"fixture-no-launch"}});
    config["contributes"]["slashCommands"][0]["session"] = serde_json::json!({
        "skill":"release-check","server":"lab","scope":"tests","placeholder":"想测试哪个功能？"
    });
    std::fs::write(manifest, config.to_string()).unwrap();
    catalog::install_plugin(&data, catalog::read_plugin(fixture.path()).unwrap()).unwrap();
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.bind_keys(crate::pane::key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new())))
        }).unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    for width in [1100., 510.] {
        visual.simulate_resize(gpui_kit::size(px(width), px(760.)));
        visual.run_until_parked();
        visual.update(|window, cx| {
            let pane = workspace.read(cx).panes[0].clone();
            let session = pane.read(cx).active_session().unwrap().clone();
            pane.update(cx, |pane,cx| pane.insert_plugin_command("release-check","example.release-kit",window,cx));
            window.render_frame(cx);
            assert!(window.find("composer-plugin-reference").visible());
            window.press("enter",cx);
            assert!(session.read(cx).items.is_empty());
            assert!(session.read(cx).extension_overrides.task.is_none());
            window.press("backspace",cx);
            assert_eq!(pane.read(cx).draft_text_for_test(cx),"");
            assert!(plugin_task::selection(session.read(cx),"testlab",cx).unwrap().is_none());
            let task = plugin_task::selection(session.read(cx),"/release-check 帮我测试列表筛选",cx).unwrap().unwrap();
            assert!(task.member_rules().contains("业务代码"));
            let expanded = crate::slash::expand_managed("/release-check 帮我测试列表筛选",project.path(),session.read(cx),cx).unwrap();
            assert_eq!(crate::plugins::strip_notes(&expanded), "Test Lab 帮我测试列表筛选");
            let id = uuid::Uuid::new_v4();
            extensions::overrides::save(id,&extensions::Overrides { task:Some(task), ..Default::default() }).unwrap();
            let mut choices = extensions::overrides::load(id);
            let resolve = |choices: &extensions::Overrides| extensions::resolve_for(&data,project.path(),"pi",false,false,choices,"",&[],extensions::Resolution::Preview);
            let (set,_) = resolve(&choices).unwrap();
            assert!(set.instructions.unwrap().contains("project_inspect"));
            assert!(set.test_service.unwrap().ends_with("lab"));
            choices.mcp_off.insert("lab".into());
            assert!(resolve(&choices).is_err());
        });
    }
}

#[gpui_kit::test]
fn skill_hub_rows_open_menus_and_a_drawer_that_keeps_focus(cx: &mut TestAppContext) {
    use crate::extensions::{Library, Scope, catalog, root};
    let data = root();
    let skill = tempfile::tempdir().unwrap();
    std::fs::write(skill.path().join("SKILL.md"), "---\nname: hub-probe\ndescription: 用来检查技能页\n---\n\n先读这一段。\n").unwrap();
    catalog::add_skill(&data, skill.path(), true, Scope::All).unwrap();
    let project = tempfile::tempdir().unwrap();
    let (handle, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::apply_test(cx);
        cx.bind_keys(key_bindings());
        cx.set_global(AgentHost::fixture());
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new_with(window, cx, Some(project.path().into()), Some(Vec::new())))
        })
        .unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let mut generation = 0usize;
    for width in [1440., 640.] {
        visual.simulate_resize(gpui_kit::size(px(width), px(760.)));
        visual.update(|window, cx| {
            workspace.update(cx, |workspace, cx| workspace.show_settings(SettingsTab::Skills, window, cx));
            window.render_frame(cx);
            let more = window.find(("hub-more", 0usize));
            assert!(more.visible() && more.bounds().right() <= px(width), "the row menu button fits at {width}px");
            window.right_click(("hub-main", 0usize), cx);
            window.render_frame(cx);
            assert!(workspace.read(cx).session_menu.is_some(), "right-click opens the row menu");
            window.press("escape", cx);
            assert!(workspace.read(cx).session_menu.is_none());
            window.click(("hub-main", 0usize), cx);
        });
        generation += 1;
        visual.run_until_parked();
        visual.executor().advance_clock(std::time::Duration::from_millis(260));
        visual.update(|window, cx| {
            window.render_frame(cx);
            let drawer = window.find(("hub-drawer-trap", generation));
            assert_eq!(drawer.focused(), Some(true), "the drawer itself takes focus");
            assert!(drawer.bounds().right() <= px(width) + px(1.));
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(window.try_find(("hub-drawer-trap", generation)).is_some(), "a bare Enter triggers nothing");
            assert!(Library::load(&data).unwrap().skills[0].on);
            for _ in 0..12 {
                window.press("tab", cx);
            }
            window.render_frame(cx);
            assert_eq!(window.find(("hub-drawer-trap", generation)).focused(), Some(true), "Tab stays inside the drawer");
            window.press("escape", cx);
        });
        visual.run_until_parked();
        visual.executor().advance_clock(std::time::Duration::from_millis(200));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find(("hub-drawer-trap", generation)).is_none(), "Esc closes the drawer");
        });
    }
}
