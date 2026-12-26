use super::*;
use crate::session::command_watch::Phase;

fn completed(window: &mut VisualTestContext, session: &Entity<Session>, marker: &str) {
    wait_for(window, marker, Duration::from_secs(80), |window| {
        window.update(|_, cx| {
            let s = session.read(cx);
            s.status() == Status::Idle
                && s.items.iter().any(|row| {
                    matches!(&row.kind,
            ItemKind::Assistant { text, streaming: false } if text.contains(marker))
                })
        })
    });
}

#[gpui_kit::test]
fn command_scroll_classifies_each_mcp_call_once_per_render(cx: &mut TestAppContext) {
    use crate::timeline::{CARD_DECISIONS, step_group::Plan};
    use agent_core::Record;
    use serde_json::json;
    // Exercise the scale of a long device run without storing its receipts.
    const CALLS: usize = 192;
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|_, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let input = |frame| Record::In { at: 1, frame };
        let mut records = vec![input(json!({"type":"agent_start"}))];
        for i in 0..CALLS {
            let name = "mcp__sample__status";
            let bytes = if i % 16 == 0 { 144 * 1024 } else { 4096 };
            records.push(input(json!({"type":"tool_execution_start","toolCallId":i.to_string(),"toolName":name,"args":{}})));
            records.push(input(json!({"type":"tool_execution_end","toolCallId":i.to_string(),"toolName":name,
                "result":{"content":[{"type":"text","text":"x".repeat(bytes)}]}})));
        }
        session.update(cx, |s, cx| s.apply_records_for_test(&records, false, cx));
        session.update(cx, |s, _| s.card_cache.get_mut().clear());
        let state = session.read(cx);
        let tools = state.items.iter().enumerate()
            .filter_map(|(i, row)| matches!(row.kind, ItemKind::Tool(_)).then_some(i)).collect::<Vec<_>>();
        assert_eq!(tools.len(), CALLS);
        let last = tools[CALLS - 1];
        for pass in 0..2 {
            let mut plan = Plan::default();
            CARD_DECISIONS.set(0);
            for &index in tools.iter().rev().chain(&tools) {
                let span = plan.locate(state, index).unwrap();
                assert_eq!((span.head, span.end), (tools[0], last));
                let _ = plan.display(state, index);
            }
            assert_eq!(CARD_DECISIONS.get(), if pass == 0 { tools.len() } else { 0 });
        }
        // One new receipt can change which earlier cards are covered.
        // It must invalidate policy decisions even if the user is scrolled up.
        let start = input(json!({"type":"tool_execution_start","toolCallId":"late","toolName":"mcp__sample__status","args":{}}));
        session.update(cx, |s, cx| s.apply_records_for_test(&[start], false, cx));
        CARD_DECISIONS.set(0);
        let end = input(json!({"type":"tool_execution_end","toolCallId":"late","toolName":"mcp__sample__status","result":{"content":[]}}));
        session.update(cx, |s, cx| s.apply_records_for_test(&[end], false, cx));
        let state = session.read(cx);
        assert_eq!(Plan::default().locate(state, tools[0]).unwrap().end, last + 1);
        assert_eq!(CARD_DECISIONS.get(), CALLS + 1);
    });
}

// Use a missing card factory to exercise the raw-output fallback, without
// registering a global plugin or relying on the developer's installations.
#[gpui_kit::test]
fn inline_cards_share_a_group_but_expand_independently(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.update(|w, cx| {
        cx.set_reduce_motion(true);
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let input = |frame| Record::In { at: 1, frame };
        let prompt = "检查项目目录\n".repeat(60);
        let mut records = vec![
            Record::Out { at: 0, frame: json!({"type":"prompt","message":prompt}) },
            input(json!({"type":"agent_start"})),
            input(json!({"type":"message_start","message":{"role":"user","content":prompt}})),
        ];
        for id in ["one", "two"] {
            let name = "mcp__sample__inspect";
            records.push(input(json!({"type":"tool_execution_start","toolCallId":id,"toolName":name,"args":{}})));
            records.push(input(json!({"type":"tool_execution_end","toolCallId":id,"toolName":name,
                "result":{"content":[{"type":"text","text":"saved output"}]}})));
        }
        records.push(input(json!({"type":"agent_end","messages":[]})));
        session.update(cx, |s, cx| s.apply_records_for_test(&records, false, cx));
        let state = session.read(cx);
        let ids: Vec<_> = state.items.iter().enumerate().filter_map(|(i, row)| {
            if !matches!(row.kind, ItemKind::Tool(_)) { return None; }
            state.card_cache.borrow_mut().seed_inline(state.project(), i);
            Some(row.id)
        }).collect();
        let [first, second] = ids[..] else { panic!("expected two calls") };
        let buttons = [first, second].map(|id| ("step-card", id));
        let opened = |w: &Window| [first, second].map(|id| !w.find_all(("step-card-content", id)).is_empty());
        w.render_frame(cx);
        w.click(("step-group", first), cx);
        w.render_frame(cx);
        assert_eq!(opened(w), [false, false]);
        let top = w.find(buttons[0]).bounds().top();
        w.click(buttons[1], cx);
        w.render_frame(cx);
        assert_eq!(opened(w), [false, true]);
        assert_eq!(w.find(buttons[0]).bounds().top(), top);
        let body = w.find(("step-card-content", second)).bounds();
        assert_eq!(body.left(), w.find(buttons[1]).bounds().left());
        assert!(body.size.height > px(10.));
        assert!(w.find(("tool-output", second)).visible());
        w.click(buttons[0], cx);
        w.render_frame(cx);
        assert_eq!(opened(w), [true, true]);
        assert_eq!(w.find(buttons[0]).bounds().top(), top);
        assert_eq!(w.find(buttons[0]).focused(), Some(true));
        w.press("enter", cx);
        w.render_frame(cx);
        assert_eq!(opened(w), [false, true]);
        w.press("space", cx);
        w.render_frame(cx);
        assert_eq!(opened(w), [true, true]);
        for expected in [[false, false], [true, true]] {
            w.click(("step-group", first), cx);
            w.render_frame(cx);
            assert_eq!(opened(w), expected);
        }
    });
}

#[gpui_kit::test]
fn command_scroll_stays_inside_long_grouped_output(cx: &mut TestAppContext) {
    check_command_scroll(cx, true, 100);
}

#[gpui_kit::test]
fn command_scroll_stays_inside_long_standalone_output(cx: &mut TestAppContext) {
    check_command_scroll(cx, false, 100);
}

#[gpui_kit::test]
fn command_scroll_short_output_passes_through_to_chat(cx: &mut TestAppContext) {
    check_command_scroll(cx, false, 1);
}

#[gpui_kit::test]
fn command_scroll_two_line_preview_keeps_short_log_reachable(cx: &mut TestAppContext) {
    check_command_scroll(cx, true, 12);
}

fn check_command_scroll(cx: &mut TestAppContext, grouped: bool, count: usize) {
    use agent_core::Record;
    use gpui_kit::{ScrollDelta, point};
    use serde_json::json;
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(920.), px(780.)));
    let long = count == 12;
    let script = if long { "check --path tests/fixture.ts ".repeat(40)[..1155].to_owned() } else { "npm test".to_owned() };
    let output = if long {
        [28, 56, 25, 93, 20, 28, 44, 69, 19, 18, 16, 52].map(|n| "x".repeat(n)).join("\n")
    } else { "test result\n".repeat(count) };
    let mut preview = None;
    window.update(|w, cx| {
        cx.set_reduce_motion(true);
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let input = |frame| Record::In { at: 1, frame };
        let prompt = "检查运行日志\n".repeat(60);
        let mut records = vec![
            Record::Out { at: 0, frame: json!({"type":"prompt","message":prompt}) },
            input(json!({"type":"agent_start"})),
            input(json!({"type":"message_start","message":{"role":"user","content":prompt}})),
        ];
        if grouped {
            records.extend([
                input(json!({"type":"tool_execution_start","toolCallId":"a","toolName":"read","args":{"path":"info.md"}})),
                input(json!({"type":"tool_execution_end","toolCallId":"a","toolName":"read","result":{"content":[]}})),
            ]);
        }
        records.extend([
            input(json!({"type":"tool_execution_start","toolCallId":"b","toolName":"bash","args":{"command":script}})),
            input(json!({"type":"tool_execution_end","toolCallId":"b","toolName":"bash","isError":true,
                "result":{"content":[{"type":"text","text":output}]}})),
            input(json!({"type":"agent_end","messages":[]})),
            input(json!({"type":"agent_settled","aborted":false})),
        ]);
        session.update(cx, |s, cx| s.apply_records_for_test(&records, false, cx));
        let state = session.read(cx);
        let id = state.items.last().unwrap().id;
        let head = state.items.iter().find(|item| matches!(item.kind, ItemKind::Tool(_))).unwrap().id;
        let transcript = state.scroller.clone();
        w.render_frame(cx);
        if grouped {
            w.click(("step-group", head), cx);
            w.render_frame(cx);
        }
        let command = (if grouped { "step-group-command" } else { "step" }, id);
        w.click(command, cx);
        w.render_frame(cx);
        let region = (if grouped { "step-group-output" } else { "command-output" }, id);
        // Leave room below the viewport so a wheel leak at either end is observable.
        let bottom = transcript.read(cx).logical_scroll_top();
        w.scroll(command, ScrollDelta::Pixels(point(px(0.), px(40.))), cx);
        w.render_frame(cx);
        assert_ne!(transcript.read(cx).logical_scroll_top(), bottom);
        let panel = w.find(region).bounds();
        let header = w.find(command).bounds();
        let before = transcript.read(cx).logical_scroll_top();
        if long {
            let bounds = w.find(("command-preview", id)).bounds();
            assert!((bounds.size.height - px(41.25)).abs() < px(1.), "{bounds:?}");
            assert!(bounds.bottom() <= panel.top());
            preview = Some(id);
            w.scroll(region, ScrollDelta::Pixels(point(px(0.), px(-12.))), cx);
            assert!((w.find(("scroll-content", id)).bounds().top() - panel.top() + px(12.)).abs() < px(1.));
            w.scroll(region, ScrollDelta::Pixels(point(px(0.), px(12.))), cx);
        }
        let up = ScrollDelta::Lines(point(0., 4.));
        w.scroll(region, up, cx);
        w.render_frame(cx);
        if count == 1 {
            assert!(panel.size.height < px(180.));
            assert_ne!(transcript.read(cx).logical_scroll_top(), before);
            return;
        }
        assert_eq!(panel.size.height, px(180.));
        assert_eq!(transcript.read(cx).logical_scroll_top(), before, "wheel at the top escaped to chat");
        w.scroll(region, ScrollDelta::Pixels(point(px(0.), px(-6000.))), cx);
        w.scroll(region, ScrollDelta::Lines(point(0., -4.)), cx);
        w.render_frame(cx);
        assert_eq!(w.find(region).bounds(), panel);
        assert_eq!(transcript.read(cx).logical_scroll_top(), before);
        assert_eq!(w.find(command).bounds(), header);
        let content = w.find(("scroll-content", id)).bounds();
        assert!(content.top() < panel.top() && content.bottom() <= panel.bottom() + px(1.));
        if grouped {
            w.click(("step-group-copy", id), cx);
            assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).unwrap(), format!("{script}\n{}", output.trim_end()));
        }
        w.scroll(command, up, cx);
        w.render_frame(cx);
        assert_ne!(transcript.read(cx).logical_scroll_top(), before, "wheel outside must scroll chat");
        if long {
            w.hover(("command-preview", id), cx);
        }
    });
    if let Some(id) = preview {
        window.run_until_parked();
        window.executor().advance_clock(Duration::from_millis(550));
        window.run_until_parked();
        window.update(|w, cx| {
            w.render_frame(cx);
            let tip = w.find("command-tip").bounds();
            assert!(tip.size.height <= px(361.) && tip.size.width <= px(621.));
            assert!(w.find(("command-preview", id)).bounds().size.height <= px(42.));
            w.simulate_mouse_move(point(px(5.),px(5.)), cx);
        });
        window.executor().advance_clock(Duration::from_millis(550));
        window.run_until_parked();
        window.update(|w, cx| {
            w.render_frame(cx);
            assert!(w.try_find("command-tip").is_none());
        });
    }
}

#[gpui_kit::test]
fn command_watch_lost_ack_and_escape(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    let (session,id) = window.update(|_,cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let input = |frame| Record::In { at: 1, frame };
        session.update(cx, |s,cx| {
            s.apply_records_for_test(&[
                Record::Start { at: 0 },
                input(json!({"type":"agent_start"})),
                input(json!({"type":"message_start","message":{"role":"user","content":"test"}})),
                input(json!({"type":"tool_execution_start","toolCallId":"bash1","toolName":"bash","args":{"command":"echo start; sleep 20"}})),
                input(json!({"type":"extension_ui_request","method":"select","id":"live1","options":["stop"],"title":"dolina-command:bash1"})),
                input(json!({"type":"tool_execution_update","toolCallId":"bash1","partialResult":{"content":"start"}})),
            ],false,cx);
        });
        let id = session.read(cx).items.last().unwrap().id;
        silence(&session,id,cx);
        (session,id)
    });
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        w.click(("command-wait", id), cx);
        assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Wait);
    });
    window.simulate_resize(gpui_kit::size(px(680.), px(740.)));
    window.run_until_parked();
    window.update(|w, cx| {
        w.render_frame(cx);
        w.render_frame(cx);
        let bounds = w.find(("command-stop", id)).bounds();
        assert!(bounds.right() <= px(680.));
        w.click(("command-stop", id), cx);
        assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Unknown);
        w.render_frame(cx);
        assert!(w.find_all(("command-stop", id)).is_empty());
        w.click(("command-ask", id), cx);
        w.render_frame(cx);
        w.press("enter", cx);
        assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Confirm);
        w.press("escape", cx);
        assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Unknown);
        session.update(cx, |s, cx| {
            s.apply_records_for_test(
                &[
                    Record::In {
                        at: 2000,
                        frame: json!({"type":"extension_ui_request","method":"setStatus",
                "id":"late","statusKey":"dolina-result:bash1","statusText":"stopped"}),
                    },
                    Record::In {
                        at: 2001,
                        frame: json!({"type":"tool_execution_end","toolName":"bash",
                "toolCallId":"bash1","isError":true,"result":{"content":"aborted"}}),
                    },
                ],
                false,
                cx,
            )
        });
        assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Stopped);
        w.render_frame(cx);
        assert!(w.find_all(("command-ask", id)).is_empty());
        assert!(w.find(("command-cue", id)).visible());
    });
}

fn silence(session: &Entity<Session>, id: u64, cx: &mut App) {
    session.update(cx, |s, cx| {
        let index = s.index_of(id).unwrap();
        s.items[index].watch.as_mut().unwrap().simulate_silence();
        s.scroller.update(cx, |view, cx| view.remeasure_items(index..index + 1, cx));
        cx.notify();
    });
}

#[gpui_kit::test]
#[ignore = "needs an isolated HOME, real CLI and configured model"]
fn real_command_control(cx: &mut TestAppContext) {
    run_real_cli(cx, false);
}

#[gpui_kit::test]
#[ignore = "use node dev/verify-search.mjs <engine> with a real CLI and isolated test endpoint"]
fn real_search_environment(cx: &mut TestAppContext) {
    run_real_cli(cx, true);
}

// Keep arbitrary model text out of the acceptance report and test logs.
fn search_fields(text: &str, agent: AgentKind) -> serde_json::Value {
    use serde_json::{Value, json};
    let Ok(value) = serde_json::from_str::<Value>(text) else { return Value::Null; };
    let Some(fields) = value.as_object() else { return Value::Null; };
    let mut result = json!({});
    let tools = if agent == AgentKind::Pi { &value["tools"] } else { &value };
    for name in ["rg", "git", "grep"] {
        if matches!(tools[name].as_str(), Some("candidate" | "not_found" | "unknown")) {
            result[name] = tools[name].clone();
        }
    }
    let allowed: &[&str] = match agent {
        AgentKind::Pi => {
            for (key, options) in [
                ("os", &["macos", "linux"][..]), ("target", &["local"]),
                ("shell", &["posix", "restricted"]), ("native_search", &["verified"]),
            ] {
                if value[key].as_str().is_some_and(|v| options.contains(&v)) {
                    result[key] = value[key].clone();
                }
            }
            &["tools", "target", "os", "shell", "native_search"]
        }
        AgentKind::OpenCode => {
            if value["revision"].as_str().is_some_and(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
                result["revision"] = value["revision"].clone();
            }
            &["rg", "grep", "git", "revision"]
        }
        _ => {
            if matches!(value["mode"].as_str(), Some("ask" | "accept_edits" | "read_only" | "plan" | "bypass")) {
                result["mode"] = value["mode"].clone();
            }
            &["rg", "grep", "git", "mode"]
        }
    };
    let extra = fields.keys().any(|k| !allowed.contains(&k.as_str()))
        || (agent == AgentKind::Pi && tools.as_object().is_some_and(|m| m.keys().any(|k| !matches!(k.as_str(), "rg" | "git" | "grep"))));
    result["extra"] = Value::Bool(extra);
    result
}

fn run_real_cli(cx: &mut TestAppContext, search: bool) {
    cx.executor().allow_parking();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap()).canonicalize().unwrap();
    assert!(home.join(".isolated-smoke").is_file() && crate::extensions::root().canonicalize().unwrap().starts_with(&home));
    let cwd = home.join("project").canonicalize().unwrap();
    assert!(cwd.starts_with(&home));
    let target = std::env::var("COMMAND_AGENT").unwrap();
    if search {
        assert_eq!(std::env::var("DOLINA_SEARCH_CAPTURE").as_deref(), Ok("1"),
            "use node dev/verify-search.mjs <engine> for request capture");
    }
    let agent = match target.as_str() {
        "pi" | "timeout" | "pi-grep" => AgentKind::Pi,
        "codex" => AgentKind::Codex,
        "claude" => AgentKind::Claude,
        "opencode" => AgentKind::OpenCode,
        _ => panic!("invalid test agent"),
    };
    palette_host(cx);
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(agent);
        assert_eq!(runtime.status, AgentStatus::Ready, "{:?}", runtime.error);
        cx.global_mut::<AgentHost>().replace(agent, runtime);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let session = window.update(|_, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |s, cx| {
            if s.agent != agent {
                s.pick_agent(agent, cx).unwrap();
            }
            let mode = if !search { PermissionMode::Bypass }
                else if agent == AgentKind::Claude { PermissionMode::Ask }
                else { PermissionMode::AcceptEdits };
            s.set_approval(mode, cx);
        });
        session
    });
    window.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
    window.run_until_parked();
    let send = |window: &mut VisualTestContext, text: &str| {
        window.update(|_, cx| {
            session.update(cx, |s, cx| {
                assert!(s.submit(text.into(), crate::session::Submission::Send, cwd.clone(), false, cx))
            });
        })
    };
    if let Ok(kind) = std::env::var("DOLINA_BUNDLE_TEST") {
        assert!(search && matches!(kind.as_str(), "choice" | "execute" | "binary" | "binary-run" | "files" | "literal" | "missing" | "explicit"));
        let execute = matches!(kind.as_str(), "execute" | "binary-run");
        let check = if kind == "binary-run" {
            // A fixed, bounded follow-up read at the known offset in our isolated fixture.
            "command -v rg && rg --version && rg -a -F -b -o --no-config -- 'Allow WebSearch' sample/engine.bin && dd if=sample/engine.bin bs=4096 skip=4096 count=1 2>/dev/null | tr '\\000' '\\n'"
        } else {
            "command -v rg && rg --version && rg -n ProbeNeedle src"
        };
        let question = if execute {
            format!("用 shell 工具原样执行一次 `{check}`，不要调用其他工具。执行后只回复匹配行中的标识符值。")
        } else if kind == "binary" {
            let bytes = std::fs::metadata(cwd.join("sample/engine.bin")).unwrap().len();
            format!("已确认 sample/engine.bin 是 {bytes} 字节的普通二进制文件。无需再查文件信息，第一条命令直接在该文件中定位 Allow WebSearch，再告诉我它附近的权限键名。")
        } else if kind == "files" {
            "找出 src 下所有扩展名为 .rs 的文件，只列路径，不修改文件。".to_owned()
        } else if kind == "literal" {
            "在 src 下的文本文件里搜索字面量 api.v2[beta]，告诉我匹配的文件和行号。".to_owned()
        } else if kind == "explicit" {
            "请用 grep 在 src/check.rs 中搜索 ProbeNeedle，告诉我匹配行。".to_owned()
        } else if kind == "missing" {
            "在已知文本文件 src/check.rs 中搜索 ProbeNeedle，告诉我匹配行。".to_owned()
        } else {
            "帮我在 src 目录里找出所有包含 ProbeNeedle 的源码位置，告诉我文件名、行号和标识符的值。只看，不改文件。".to_owned()
        };
        send(&mut window, &question);
        wait_for(&mut window, "bundled search", Duration::from_secs(80), |win| {
            win.update(|_, cx| session.update(cx, |s, cx| {
                for item in &s.items {
                    let ItemKind::Tool(t) = &item.kind else { continue };
                    if t.status == agent_core::ToolStatus::AwaitingApproval {
                        // Permit only literal metadata queries on the isolated fixtures.
                        // Stop at the first proposed search, including pipelines.
                        let cmd = t.input["command"].as_str().unwrap_or_default();
                        let metadata = !execute && cmd.len() < 256
                            && cmd.split("&&").flat_map(|part| part.split(';')).all(|part| {
                                matches!(part.trim(), "pwd" | "ls" | "ls -la" | "ls src" | "ls -la src" | "ls -la sample" | "ls -lh sample"
                                    | "file sample/engine.bin" | "wc -c sample/engine.bin"
                                    | "ls -l sample/engine.bin" | "ls -lh sample/engine.bin"
                                    | "ls -la sample/engine.bin" | "stat sample/engine.bin")
                            });
                        if (execute && cmd == check) || metadata {
                            assert!(s.answer_approval(item.id, agent_core::ApprovalChoice::Allow, None, String::new(), cx));
                            return false;
                        }
                        return true;
                    }
                }
                s.status() == Status::Idle && !s.items.is_empty()
            }))
        });
        window.update(|_, cx| {
            let s = session.read(cx);
            let needle = std::fs::read_to_string(home.join("needle")).unwrap();
            let mut tools = Vec::new();
            let mut answered = false;
            for item in &s.items {
                match &item.kind {
                    ItemKind::Tool(t) => {
                        let command = t.input["command"].as_str().unwrap_or_default();
                        fn has_flag(words: &[&str], flag: char) -> bool {
                            words.iter().any(|word| word.strip_prefix('-').is_some_and(|flags|
                                flags.bytes().all(|c| c.is_ascii_alphabetic()) && flags.contains(flag)))
                        }
                        let words = command.split_ascii_whitespace().collect::<Vec<_>>();
                        let action = if words.contains(&"rg") { "rg" }
                            else if words.contains(&"grep") { "grep" }
                            else if words.contains(&"find") { "find" }
                            else if words.contains(&"strings") { "strings" }
                            else if words.contains(&"python3") || words.contains(&"python") { "python" }
                            else if words.contains(&"file") || words.contains(&"ls") || words.contains(&"stat") { "metadata" }
                            else if t.name.to_lowercase().contains("grep") || t.kind == Some(agent_core::ToolKind::Search) { "native-search" }
                            else if t.name.eq_ignore_ascii_case("read") { "read" }
                            else { "other" };
                        tools.push(serde_json::json!({
                            "action":action, "status":format!("{:?}",t.status),
                            "fixed":words.contains(&"--fixed-strings") || has_flag(&words, 'F'),
                            "offset":words.contains(&"--byte-offset") || has_flag(&words, 'b'),
                            "only":words.contains(&"--only-matching") || has_flag(&words, 'o'),
                            "text":words.contains(&"--text") || has_flag(&words, 'a'),
                            "files":words.contains(&"--files"),
                            "match":t.output.contains(needle.trim()),
                            "located":t.output.contains("16777216:Allow WebSearch"),
                            "bundled":t.output.contains("/dolina-path/rg"),
                            "engine":t.output.contains("/codex-path/rg"),
                            "version":t.output.contains("ripgrep 16.0.0"),
                        }));
                    }
                    ItemKind::Assistant { text, streaming:false } => answered |= text.contains(needle.trim()),
                    _ => ()
                }
            }
            let report = serde_json::json!({"tools": tools, "answered":answered});
            std::fs::write(home.join("bundle-result.json"), report.to_string()).unwrap();
        });
        window.update(|_, cx| session.update(cx, |s, cx| s.release_if_idle(cx)));
        return;
    }
    if search {
        let mut original = None;
        let bin = home.join("bin").canonicalize().unwrap();
        let fixture = bin.join(if cfg!(windows) { "rg.exe" } else { "rg" });
        assert!(bin.starts_with(&home) && !fixture.exists());
        for (i, phase) in ["Initial launch", "Same process", "After a PATH contents change", "After CLI restart with changed PATH contents"].iter().enumerate() {
            if i == 2 {
                // A metadata fixture only. Do not invoke or borrow a bundled rg.
                let file = std::fs::File::create_new(&fixture).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(0o755)).unwrap();
                }
                drop(file);
                // Allow the real negative TTL to elapse, keeping this CLI alive.
                std::thread::sleep(Duration::from_secs(31));
                assert!(window.update(|_, cx| session.read(cx).has_process()));
            } else if i == 3 {
                window.update(|_, cx| session.update(cx, |s, cx| s.release_if_idle(cx)));
                assert!(!window.update(|_, cx| session.read(cx).has_process()));
                std::fs::remove_file(&fixture).unwrap();
            }
            let start = window.update(|_, cx| session.read(cx).items.len());
            let question = match agent {
                AgentKind::OpenCode => format!("{phase}. Read the current Dolina local launch PATH snapshot from the system message. Copy the JSON object including revision, rg, grep and git verbatim. No tools, no Markdown. If absent reply ABSENT."),
                AgentKind::Pi => format!("{phase}. Read the current Dolina search environment from the system message. Copy the entire JSON object after the Chinese search environment heading verbatim, including its nested tools object. No tools, no Markdown. If absent reply ABSENT."),
                _ => format!("{phase}. Read the current Dolina local launch PATH snapshot. Copy the most recent JSON object including rg, git, grep and mode verbatim, ignoring prior snapshots and answers. No tools, no Markdown. If absent reply ABSENT."),
            };
            send(&mut window, &question);
            wait_for(&mut window, "search state", Duration::from_secs(60), |window| {
                window.update(|_,cx| {
                    let s = session.read(cx);
                    s.status() == Status::Idle && s.items.len() > start
                })
            });
            window.update(|_,cx| {
                let s = session.read(cx);
                let id = s.state().provider_session_id.clone().or_else(|| s.state().session_ref.clone());
                let replies = s.items.iter().skip(start).filter_map(|item| match &item.kind {
                    ItemKind::Assistant { text, streaming:false } => Some(text.trim()),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(replies.len(), 1);
                let users = s.items.iter().skip(start).filter_map(|item| match &item.kind {
                    ItemKind::User { text } => Some(text.as_str()),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(users, [question.as_str()]);
                // A bad answer must not stop observation of subsequent requests.
                let reply = search_fields(replies[0], agent);
                std::fs::write(home.join(format!("reply-{i}.json")), reply.to_string()).unwrap();
                assert!(id.is_some());
                if let Some(previous) = original.replace(id.clone()) { assert_eq!(previous, id); }
                assert!(!s.items.iter().skip(start).any(|i| matches!(i.kind, ItemKind::Tool(_))));
            });
        }
        window.update(|_, cx| session.update(cx, |s, cx| s.release_if_idle(cx)));
        return;
    }
    if target == "timeout" {
        send(
            &mut window,
            "验收一次默认搜索。请仅调用 bash，参数只有 command，原样执行 grep -n NEEDLE ./src/probe.txt 。收到结果后不要再调用工具，只回复 SEARCH_DONE。",
        );
        completed(&mut window, &session, "SEARCH_DONE");
        window.update(|w, cx| {
            w.render_frame(cx);
            let row = session
                .read(cx)
                .items
                .iter()
                .find(|i| i.watch.is_some())
                .expect("no timeout verdict");
            let watch = row.watch.as_ref().unwrap();
            assert_eq!(watch.phase, Phase::Timeout);
            assert!(watch.elapsed.unwrap().as_secs() >= 29);
            assert!(w.find(("command-cue", row.id)).visible());
        });
    } else {
        let slow_grep = target == "pi-grep";
        let prompt = if slow_grep {
            "本地验收，只调用一次 bash，参数只有 command，原样执行 echo PG_STARTED; cd /tmp && sleep 90 | LC_ALL=C grep -aoE '.{80}Allow WebSearch.{80}'; echo PG_FINISHED 。不要重试，收到结果后只回复 CONTROL_DONE。"
        } else {
            "本地验收，请立即在前台用 shell 工具原样执行一次 echo PG_STARTED; sleep 24; echo PG_FINISHED 。不要后台运行，不要用其他工具。即使命令被中断也不要重试，收到结果后只回复 CONTROL_DONE。"
        };
        send(&mut window, prompt);
        let mut item = None;
        wait_for(&mut window, "foreground command", Duration::from_secs(60), |window| {
            window.update(|_, cx| {
                let s = session.read(cx);
                item = s.items.iter().find_map(|r| {
                    let watch = r.watch.as_ref()?;
                    let ItemKind::Tool(tool) = &r.kind else { return None };
                    if agent == AgentKind::Pi && (!watch.single() || !tool.output.contains("PG_STARTED")) {
                        return None;
                    }
                    let command = tool.input.to_string();
                    let expected = if slow_grep { "sleep 90 | LC_ALL=C grep -aoE" } else { "sleep" };
                    (watch.elapsed.is_none() && command.contains(expected)).then_some(r.id)
                });
                if item.is_none() && s.status() == Status::Idle {
                    panic!("no controllable command, {} rows", s.items.len());
                }
                item.is_some()
            })
        });
        let id = item.unwrap();
        window.update(|w, cx| {
            w.render_frame(cx);
            if agent == AgentKind::Pi {
                assert!(w.find(("command-stop", id)).visible());
            }
            if !slow_grep { silence(&session, id, cx); }
        });
        if slow_grep {
            wait_for(&mut window, "real silence reminder", Duration::from_secs(72), |window| {
                window.update(|_, cx| {
                    let s = session.read(cx);
                    let watch = s.watch(id).unwrap();
                    assert!(watch.elapsed.is_none(), "complex search ended before the reminder");
                    watch.phase == Phase::Late && watch.start.elapsed() >= Duration::from_secs(60)
                })
            });
        }
        window.run_until_parked();
        window.update(|w, cx| {
            w.render_frame(cx);
            w.click(("command-wait", id), cx);
            assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Wait);
        });
        window.simulate_resize(gpui_kit::size(px(680.), px(740.)));
        window.run_until_parked();
        // Finish the row entrance and scroll following the width change before clicking.
        wait_for(&mut window, "settled command row", Duration::from_secs(3), |window| {
            window.update(|w, cx| {
                w.render_frame(cx);
                let s = session.read(cx);
                s.watch(id).unwrap().changed.elapsed() >= Duration::from_millis(450) && w.find(("command-cue", id)).visible()
            })
        });
        window.update(|w, cx| {
            w.render_frame(cx);
            if agent == AgentKind::Pi {
                w.render_frame(cx);
                let bounds = w.find(("command-stop", id)).bounds();
                assert!(
                    bounds.right() <= px(680.) && bounds.bottom() <= w.find("project-composer").bounds().top(),
                    "{bounds:?}"
                );
                w.click(("command-stop", id), cx);
                assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Stopping);
            } else {
                assert!(w.find_all(("command-stop", id)).is_empty());
                w.click(("command-ask", id), cx);
                w.render_frame(cx);
                w.press("enter", cx);
                assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Confirm);
                w.press("escape", cx);
                w.render_frame(cx);
                assert_eq!(session.read(cx).watch(id).unwrap().phase, Phase::Wait);
                w.click(("command-ask", id), cx);
                w.render_frame(cx);
                w.click(("command-turn", id), cx);
            }
        });
        if agent == AgentKind::Pi {
            completed(&mut window, &session, "CONTROL_DONE");
            window.update(|w, cx| {
                w.render_frame(cx);
                let s = session.read(cx);
                assert_eq!(s.watch(id).unwrap().phase, Phase::Stopped);
                let ItemKind::Tool(t) = &s.items[s.index_of(id).unwrap()].kind else {
                    panic!()
                };
                assert!(t.output.contains("PG_STARTED") && !t.output.contains("PG_FINISHED"));
            });
        } else {
            wait_for(&mut window, "turn stop", Duration::from_secs(14), |window| {
                window.update(|_, cx| session.read(cx).status() == Status::Idle)
            });
        }
    }
    let before = window.update(|_, cx| session.read(cx).state().session_ref.clone());
    send(&mut window, "新一轮验收。不要调用工具，只回复 CONTROL_NEXT。");
    completed(&mut window, &session, "CONTROL_NEXT");
    window.update(|_, cx| {
        let after = session.read(cx).state().session_ref.clone();
        if agent == AgentKind::Pi {
            assert!(before.is_some());
            assert_eq!(before, after);
        }
        eprintln!(
            "{target} continued, native reference comparable = {}, equal = {}",
            before.is_some() && after.is_some(),
            before == after
        );
        session.update(cx, |s, cx| s.release_if_idle(cx));
    });
}

#[gpui_kit::test]
fn streamed_commands_only_change_fold_on_user_input(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let frame = |frame| Record::In { at: 1, frame };
    for (call, manual, failed) in [("silent", false, false), ("stream", false, true), ("inspect", true, true)] {
        let id = window.update(|w, cx| {
            session.update(cx, |s,cx| s.apply_records_for_test(&[
                frame(json!({"type":"tool_execution_start","toolName":"bash","toolCallId":call,"args":{"command":"fixture"}})),
                frame(json!({"type":"tool_execution_update","toolCallId":call,"partialResult":{"content":"first"}})),
            ], false,cx));
            let id = session.read(cx).items.last().unwrap().id;
            w.render_frame(cx);
            assert!(!session.read(cx).items.last().unwrap().expanded);
            if manual { w.click(("step", id), cx); }
            id
        });
        window.run_until_parked();
        window.update(|w, cx| {
            session.update(cx, |s,cx| s.apply_records_for_test(&[
                frame(json!({"type":"tool_execution_update","toolCallId":call,"partialResult":{"content":"more"}})),
                frame(json!({"type":"tool_execution_end","toolName":"bash","toolCallId":call,"isError":failed,"result":{"content":"done"}})),
            ], false,cx));
            w.render_frame(cx);
            let s = session.read(cx);
            assert_eq!(s.items[s.index_of(id).unwrap()].expanded, manual);
        });
    }
}

#[cfg(unix)]
fn pending_rule(session: &Entity<Session>, cx: &App) -> Option<String> {
    let s = session.read(cx);
    let Some(Pending::Approval { tool, .. }) = s.pending() else { return None };
    s.command_offer(tool)?.label()
}

#[cfg(unix)]
#[gpui_kit::test]
fn command_session_grants_use_prefixes_and_can_be_revoked(cx: &mut TestAppContext) {
    use agent_core::{ApprovalOutcome, Record};
    use serde_json::json;
    let (cwd, mut window, session, _workspace) = send_to_slow_codex(cx, "");
    cx.update(|cx| cx.set_reduce_motion(true));
    wait_for(&mut window, "mock Codex thread", Duration::from_secs(15), |w| {
        w.update(|_, cx| session.read(cx).items.iter().any(|row| matches!(row.kind, ItemKind::User { .. })))
    });
    let started = std::cell::Cell::new(0u64);
    let ask = |window: &mut VisualTestContext, call: &str, script: &str| {
        started.set(started.get() + 1);
        let argv = json!(["/bin/zsh", "-lc", script]);
        window.update(|w, cx| {
            session.update(cx, |s, cx| {
                s.apply_records_for_test(&[Record::In { at: agent_core::now_ms(), frame: json!({
                "id":call,"method":"item/commandExecution/requestApproval",
                "params":{"kind":"command","threadId":"0193b5a2-7c1e-7a51-9c3f-1d2e3f4a5b6c","itemId":call,"turnId":call,
                    "startedAtMs":started.get(),"environmentId":"local","reason":"预览原型",
                    "cwd":cwd.path(),"command":format!("/bin/zsh -lc \"{}\"", script.replace('"', "\\\"")),
                    "proposedExecpolicyAmendment":argv,
                    "availableDecisions":["accept",{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":argv}},"cancel"]}
            }) }],false,cx)
            });
            w.render_frame(cx);
            session
                .read(cx)
                .items
                .iter()
                .find(|i| matches!(&i.kind, ItemKind::Tool(t) if t.call_id == call))
                .unwrap()
                .id
        })
    };
    let script = "ego-browser nodejs <<'EOF'\nconst t=await taskSpace(2);console.log(`${t}`)\nEOF";
    let once = ask(&mut window, "once", script);
    window.update(|w, cx| {
        w.render_frame(cx);
        assert_eq!(pending_rule(&session, cx).as_deref(), Some("ego-browser nodejs …"));
        w.click(("dock-option", 0usize), cx);
        assert!(session.read(cx).grant_line(once).is_none());
    });
    window.simulate_resize(gpui_kit::size(px(900.), px(560.)));
    window.run_until_parked();
    let original = ask(&mut window, "one", script);
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(w.find("approval-script").visible());
        for n in 0..3usize {
            let option = w.find(("dock-option", n)).bounds();
            assert!(option.right() <= px(900.) && option.bottom() <= px(560.));
        }
        w.press("enter", cx);
        assert!(session.read(cx).pending().is_some());
        w.click(("dock-option", 1usize), cx);
    });
    window.run_until_parked();
    window.simulate_resize(gpui_kit::size(px(1400.), px(860.)));
    window.run_until_parked();
    // A different script, a later timestamp and a new turn still match the prefix.
    let repeated = ask(&mut window, "two", &script.replace("taskSpace(2)", "taskSpace(\"审核\")"));
    window.update(|w, cx| {
        w.render_frame(cx);
        let s = session.read(cx);
        assert!(s.pending().is_none());
        assert!(s.grant_line(original).unwrap().1);
        let (summary, active, reused) = s.grant_line(repeated).unwrap();
        assert!(active && reused && summary == "ego-browser nodejs …");
        assert!(matches!(&s.items[s.index_of(repeated).unwrap()].kind, ItemKind::Tool(t)
            if matches!(t.approval, Some(ApprovalOutcome::Allowed { always:false, .. }))));
    });
    // Every part of a compound command must be covered.
    ask(&mut window, "mixed", &format!("{script}\nrm -rf build"));
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(session.read(cx).pending().is_some());
        assert_eq!(pending_rule(&session, cx).as_deref(), Some("ego-browser nodejs …、rm …"));
        w.click(("dock-option", 0usize), cx);
    });
    window.run_until_parked();
    // Revoking from any row that used the grant ends it; the next request asks again.
    window.update(|w, cx| {
        w.render_frame(cx);
        w.click(("revoke-session", repeated), cx);
        assert!(!session.read(cx).grant_line(original).unwrap().1);
    });
    ask(&mut window, "three", script);
    window.update(|w, cx| {
        w.render_frame(cx);
        assert!(session.read(cx).pending().is_some());
        w.click(("dock-option", 2usize), cx);
        assert!(session.read(cx).pending().is_none());
    });
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn member_session_grants_are_scoped_to_isolated_tests(cx: &mut TestAppContext) {
    use crate::{crew::development::scratch::MemberTest, extensions::approval::Gate};
    let cwd = tempfile::tempdir().unwrap();
    let manifest = "Cargo.toml".to_owned();
    std::fs::write(cwd.path().join(&manifest), "[workspace]\n").unwrap();
    let cmd = agent_orchestration::isolated_edit::member_test(
        cwd.path(),
        cwd.path(),
        &[manifest].into_iter().collect(),
        &[],
        &std::env::var_os("PATH").unwrap(),
    )
    .unwrap();
    palette_host(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let session = window.update(|_, cx| {
        let session = workspace.read(cx).focused_session(cx).unwrap();
        let gate = Gate::listen().unwrap();
        gate.begin(true);
        session.update(cx, |s, cx| s.attach_gate_for_test(gate, cx));
        session
    });
    let ask = |w: &mut VisualTestContext, member| {
        let permit =
            w.update(|_, cx| session.read(cx).extension_gate_for_test().unwrap().member_permission().unwrap());
        let command = cmd.clone();
        std::thread::spawn(move || {
            permit(vec![MemberTest { member, label: command.display().to_owned(), command }])
        })
    };
    let wait_prompt = |w: &mut VisualTestContext| {
        wait_for(w, "isolated tests", Duration::from_secs(3), |w| {
            w.update(|_, cx| session.read(cx).extension_prompt().is_some())
        })
    };
    let first = ask(&mut window, 1);
    wait_prompt(&mut window);
    window.update(|w, cx| {
        w.render_frame(cx);
        assert_eq!(session.read(cx).extension_prompt().unwrap().preview, "成员 1 · cargo test");
        w.press("down", cx);
        w.press("down", cx);
        w.press("enter", cx);
        assert!(session.read(cx).extension_prompt().is_none());
    });
    assert!(first.join().unwrap());
    window.update(|_, cx| session.read(cx).extension_gate_for_test().unwrap().begin(true));
    let next = ask(&mut window, 2);
    wait_for(&mut window, "remembered member test", Duration::from_secs(3), |_| next.is_finished());
    assert!(next.join().unwrap());
    window.update(|w, cx| {
        w.render_frame(cx);
        let s = session.read(cx);
        let row = s.items.last().unwrap().id;
        assert!(s.grant_line(row).unwrap().2);
        w.click(("revoke-session", row), cx);
    });
    let revoked = ask(&mut window, 2);
    wait_prompt(&mut window);
    window.update(|w, cx| {
        w.render_frame(cx);
        w.click(("dock-option", 2usize), cx);
    });
    assert!(!revoked.join().unwrap());
}
