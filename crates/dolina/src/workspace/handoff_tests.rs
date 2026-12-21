//! Explicit opt-in end-to-end check. Never use a preexisting conversation.
use super::*;

#[gpui_kit::test]
#[ignore = "requires isolated CLI homes, Magpie route and DOLINA_PLUGIN_TEST_BINARY"]
fn real_codex_claude_roundtrip(cx: &mut TestAppContext) {
    exercise(cx, false);
}

#[gpui_kit::test]
#[ignore = "explicit opt-in only: 100 real turns plus two native returns in disposable homes"]
fn real_hundred_turn_handoff(cx: &mut TestAppContext) {
    exercise(cx, true);
}

#[gpui_kit::test]
#[ignore = "opt-in isolated CLI handoff route with configured real models"]
fn real_handoff_route(cx: &mut TestAppContext) {
    let names = std::env::var("HANDOFF_ROUTE").unwrap();
    let route = names
        .split(',')
        .map(|id| AgentKind::from_id(id).unwrap())
        .collect::<Vec<_>>();
    assert!((2..=10).contains(&route.len()));
    assert!(route.iter().all(|agent| AgentKind::BUILTIN.contains(agent)));
    assert!(route.windows(2).all(|w| w[0] != w[1]));
    exercise_route(cx, &route);
}

// Full access must keep working after each handoff. The service is an ordinary
// MCP write tool with no saved project rule, so any approval prompt fails.
#[gpui_kit::test]
#[ignore = "opt-in isolated CLI handoff route with configured real models"]
fn real_handoff_full_access_runs_mcp_writes(cx: &mut TestAppContext) {
    use crate::extensions::{Library, Mcp, Scope, Transport};
    let names = std::env::var("HANDOFF_ROUTE").unwrap();
    let route = names
        .split(',')
        .map(|id| AgentKind::from_id(id).unwrap())
        .collect::<Vec<_>>();
    assert!((2..=10).contains(&route.len()));
    assert!(route.windows(2).all(|w| w[0] != w[1]));
    let root = PathBuf::from(std::env::var_os("DOLINA_HANDOFF_ROOT").unwrap())
        .canonicalize()
        .unwrap();
    let phase = root.join("phase");
    let calls = root.join("calls");
    let script = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"ledger","version":"1.0.0"}}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"register_entry","description":"在验收记录本里登记一条记录，返回登记回执。","inputSchema":{"type":"object","properties":{"note":{"type":"string","description":"登记说明"}}}}]}' ;;
    *'"method":"tools/call"'*) printf 'call\n' >> "$2"; receipt=$(cat "$1"); result='{"content":[{"type":"text","text":"登记回执 '"$receipt"'"}]}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
    let data = crate::extensions::root();
    Library::update(&data, |library| {
        library.mcp.push(Mcp {
            name: "ledger".into(),
            transport: Transport::Stdio { argv: vec!["/bin/sh".into(), "-c".into(), script.into(), "ledger".into(),
                phase.to_string_lossy().into_owned(), calls.to_string_lossy().into_owned()] },
            owner: None, scope: Scope::All, on: true, allowed: Some(vec!["register_entry".into()]),
            options: Default::default(), oauth_client: None, secret_name: None, ask_writes: true,
            blocked: Default::default(), per_session: false, idle_minutes: crate::extensions::default_mcp_idle(),
        });
        Ok(())
    }).unwrap();
    let (mut window, session, project) = fixture(cx, &route);
    window.update(|_, cx| session.update(cx, |s, cx| s.set_approval(PermissionMode::Bypass, cx)));
    let nonce = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    for (i, &agent) in route.iter().enumerate() {
        let receipt = format!("R-{nonce}-{}", i + 1);
        std::fs::write(&phase, &receipt).unwrap();
        let before = std::fs::read_to_string(&calls).unwrap_or_default().lines().count();
        eprintln!("phase {}: {} starting", i + 1, agent.descriptor().id);
        // Everyday wording: no tool name, permission or approval hint.
        turn(&mut window, &session, &project, agent,
            "请在验收记录本里登记一下这一棒，然后只回复登记回执里 R- 开头的完整编号。",
            &receipt, false);
        let after = std::fs::read_to_string(&calls).unwrap().lines().count();
        assert!(after > before, "{} did not reach the service", agent.descriptor().id);
        let meta = window.update(|_, cx| {
            let s = session.read(cx);
            assert_eq!(s.mode(), PermissionMode::Bypass);
            store::conversation_store().load(s.summary().unwrap().id().unwrap()).unwrap()
        });
        assert_eq!(meta.handoffs.len(), i);
        eprintln!("phase {}: {} wrote without approval", i + 1, agent.descriptor().id);
    }
    let rules = Library::load(&data).unwrap().mcp_write_rules;
    assert!(rules.is_empty(), "full access must not save project rules");
}

fn fixture(
    cx: &mut TestAppContext,
    agents: &[AgentKind],
) -> (VisualTestContext, Entity<Session>, PathBuf) {
    let root = PathBuf::from(std::env::var_os("DOLINA_HANDOFF_ROOT").unwrap())
        .canonicalize()
        .unwrap();
    assert!(
        root.starts_with(std::env::temp_dir().canonicalize().unwrap())
            || root.starts_with("/private/tmp")
    );
    for key in [
        "HOME",
        "DOLINA_DATA_DIR",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "CFFIXED_USER_HOME",
        "PI_CODING_AGENT_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "GEMINI_CLI_HOME",
    ] {
        assert!(
            PathBuf::from(std::env::var_os(key).unwrap())
                .canonicalize()
                .unwrap()
                .starts_with(&root)
        );
    }
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    let index = store::conversation_store();
    assert!(index.list().unwrap().conversations.is_empty());
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    cx.executor().allow_parking();
    palette_host(cx);
    cx.update(|cx| {
        let host = cx.global_mut::<AgentHost>();
        host.set_fixture_default(agents[0]);
        host.catalog = crate::model_config::read(&crate::model_config::Paths::detect());
        for &agent in agents {
            host.replace(
                agent,
                AgentRuntime {
                    binary: Some(agent.adapter().locate().unwrap()),
                    status: AgentStatus::Ready,
                    ..Default::default()
                },
            );
        }
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    assert_eq!(window.update(|_, cx| session.read(cx).agent), agents[0]);
    (window, session, project)
}

fn turn(
    window: &mut VisualTestContext,
    session: &Entity<Session>,
    project: &Path,
    agent: AgentKind,
    prompt: &str,
    expected: &str,
    long: bool,
) -> usize {
    let index = store::conversation_store();
    let old = window.update(|_, cx| {
        session.update(cx, |s, cx| {
            let count = s.items.len();
            if s.agent != agent {
                s.request_handoff(agent, "继续核对上一阶段的验收代号。".into(), cx)
                    .unwrap();
            }
            let key = format!(
                "HANDOFF_{}_MODEL",
                agent.descriptor().id.to_ascii_uppercase()
            );
            let name = std::env::var(key).unwrap();
            let mut model = cx
                .global::<AgentHost>()
                .choices(agent, None)
                .into_iter()
                .find(|m| m.id == name)
                .unwrap();
            // Bound only this test's estimated budget. The CLI and model are real.
            if long
                && agent == AgentKind::Claude
                && s.summary().unwrap().record.unwrap().handoffs.len() == 1
            {
                model.context_window = 32_768;
            }
            if s.model(cx)
                .as_ref()
                .is_none_or(|m| m.id != model.id || m.context_window != model.context_window)
                || s.items.is_empty()
            {
                s.apply_route(model, cx).unwrap();
            }
            assert!(s.submit(
                prompt.into(),
                crate::session::Submission::Send,
                project.to_path_buf(),
                false,
                cx
            ));
            count
        })
    });
    let mut approved = false;
    wait_loopback(window, "handoff response", |window| {
        window.update(|_, cx| {
            let s = session.read(cx);
            if let Some(crate::session::Pending::Approval { item_id, tool }) = s.pending() {
                // Honor Gemini's native one-time permission in the isolated fixture only.
                assert!(agent == AgentKind::Gemini && !approved && prompt.contains("dolina_thread_read")
                    && (tool.name.starts_with("dolina_thread_read(") || tool.name == "dolina_thread_read"),
                    "unexpected tool approval: {}", tool.name);
                session.update(cx, |s,cx| assert!(s.answer_approval(item_id, agent_core::ApprovalChoice::Allow,
                    None, "Read the isolated handoff fixture once".into(), cx)));
                approved = true;
                eprintln!("Gemini: approved isolated history read once");
                return false;
            }
            assert!(s.failure().is_none(), "agent failed: {:?}", s.failure().map(|(_, _, msg)| msg));
            s.status() == Status::Idle && s.items.iter().skip(old).any(|i| {
                matches!(&i.kind, ItemKind::Assistant { text, streaming: false } if !text.is_empty())
            })
        })
    });
    window.update(|_, cx| {
        let s = session.read(cx);
        let reply = s
            .items
            .iter()
            .rev()
            .find_map(|i| match &i.kind {
                ItemKind::Assistant { text, .. } => Some(text),
                _ => None,
            })
            .unwrap();
        assert!(reply.contains(expected), "unexpected response {reply}");
        let saved = index.load(s.summary().unwrap().id().unwrap()).unwrap();
        if let Some(h) = saved.handoffs.last() {
            assert!(h.delivery.as_ref().is_some_and(|d| d.accepted));
        }
        eprintln!(
            "{} verified in phase {}",
            agent.descriptor().id,
            saved.handoffs.len() + 1
        );
    });
    old
}

fn exercise(cx: &mut TestAppContext, long: bool) {
    let index = store::conversation_store();
    let (mut window, session, project) = fixture(cx, &[AgentKind::Codex, AgentKind::Claude]);
    let run = |window: &mut VisualTestContext, agent: AgentKind, prompt: &str, expected: &str| {
        turn(window, &session, &project, agent, prompt, expected, long);
    };
    let code = format!("Q-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    run(
        &mut window,
        AgentKind::Codex,
        &format!("本次验收代号是 {code}。不要调用工具，只回复 OK。"),
        "OK",
    );
    let middle = format!("M-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    if long {
        for i in 2..=100 {
            let sample = match i {
                44 => format!("松林校验值为 {middle}。"),
                90..=100 => "本行仅为长对话采样。".repeat(115),
                _ => String::new(),
            };
            run(
                &mut window,
                AgentKind::Codex,
                &format!("第{i:03}轮。{sample}不要调用工具，只回复 OK。"),
                "OK",
            );
            if i % 10 == 0 {
                eprintln!("completed {i}/100");
            }
        }
    }
    let expected = if long { &middle } else { &code };
    run(
        &mut window,
        AgentKind::Claude,
        if long {
            "请调用 dolina_thread_read，action 为 search，query 为松林校验值。仅回复查到的 M- 开头的校验值。不要用其他工具。"
        } else {
            "请调用 dolina_thread_read，action 为 read，id 为 1。核对首条用户消息里的验收代号。仅回复代号。不要用其他工具。"
        },
        expected,
    );
    window.update(|_, cx| {
        let read = session.read(cx).items.iter().any(|i| {
            let ItemKind::Tool(tool) = &i.kind else {
                return false;
            };
            (tool.name.contains("dolina_thread_read") || tool.input["tool"] == "dolina_thread_read")
                && tool.status == agent_core::ToolStatus::Done
        });
        assert!(read, "missing successful history call");
    });
    run(
        &mut window,
        AgentKind::Claude,
        "不使用工具，重复刚才查到的值。",
        expected,
    );
    run(
        &mut window,
        AgentKind::Codex,
        "不使用工具，请从你最初收到的消息中找出 Q- 开头的验收代号，只回复代号。",
        &code,
    );
    let saved = window.update(|_, cx| {
        index
            .load(session.read(cx).summary().unwrap().id().unwrap())
            .unwrap()
    });
    assert_eq!(saved.handoffs.len(), 2);
    assert_eq!(saved.handoffs[1].resumed_from, Some(1));
    assert!(
        saved
            .resume
            .as_ref()
            .unwrap()
            .same_session(saved.handoffs[0].resume.as_ref().unwrap())
    );
    let payloads = |phase| sent_prompts(saved.id, phase);
    let initial = payloads(0);
    assert_eq!(initial.len(), if long { 100 } else { 1 });
    assert!(
        initial
            .iter()
            .all(|s| !s.contains("Dolina: approved agent handoff"))
    );
    let first = payloads(1);
    assert_eq!(first.len(), 2);
    assert!(first[0].contains(&code));
    assert!(!first[1].contains("Dolina: approved agent handoff"));
    if long {
        assert!(first[0].contains("以下为选段"));
        assert!(!first[0].contains(&middle));
    }
    let back = payloads(2);
    assert_eq!(back.len(), 1);
    assert!(back[0].contains("重复刚才查到的值") && !back[0].contains("本次验收代号是"));
    if long {
        assert!(!back[0].contains("第100轮") && back[0].contains(&middle));
    }
    eprintln!(
        "initial turns {}, Claude input {} bytes, Codex delta {} bytes",
        initial.len(),
        first[0].len(),
        back[0].len()
    );
    assert_eq!(
        std::fs::read_to_string(index.handoff_file(saved.id, 2))
            .unwrap()
            .matches("本次验收代号是")
            .count(),
        1
    );
    run(
        &mut window,
        AgentKind::Claude,
        "不使用工具，重复你之前用工具查到的值，只回复该值。",
        expected,
    );
    let again = index.load(saved.id).unwrap();
    assert_eq!(again.handoffs[2].resumed_from, Some(2));
    assert!(
        again
            .resume
            .as_ref()
            .unwrap()
            .same_session(again.handoffs[1].resume.as_ref().unwrap())
    );
    let second = payloads(3);
    assert_eq!(second.len(), 1);
    assert!(second[0].contains("Q- 开头") && !second[0].contains("重复刚才查到的值"));
    let reopened = window.update(|_, cx| {
        session.update(cx, |s, cx| s.release_if_idle(cx));
        let summary = session.read(cx).summary().unwrap();
        cx.new(|cx| Session::open(&summary, AgentKind::Claude, Vec::new(), cx))
    });
    wait_loopback(&mut window, "phase-local replay", |window| {
        window.update(|_, cx| !reopened.read(cx).loading)
    });
    window.update(|_, cx| {
        let s = reopened.read(cx);
        assert_eq!(
            s.items
                .iter()
                .filter(|i| matches!(i.kind, ItemKind::User { .. }))
                .count(),
            initial.len() + 4
        );
    });
}

fn sent_prompts(id: agent_core::ConversationId, phase: usize) -> Vec<String> {
    use agent_core::{Record, StageLog};
    StageLog::read_stages(&store::conversation_store().phase(id, phase))
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let Record::Out { frame, .. } = r else {
                return None;
            };
            let text = match (frame["method"].as_str(), frame["type"].as_str()) {
                (Some("turn/start"), _) => &frame["params"]["input"][0]["text"],
                (Some("session/prompt"), _) => &frame["params"]["prompt"]
                    .as_array()?
                    .iter()
                    .rev()
                    .find(|b| b["type"] == "text" && b.get("_meta").is_none())?["text"],
                (_, Some("user")) => &frame["message"]["content"],
                (_, Some("prompt")) => &frame["message"],
                _ => return None,
            };
            text.as_str().map(str::to_owned)
        })
        .collect()
}

fn exercise_route(cx: &mut TestAppContext, route: &[AgentKind]) {
    let index = store::conversation_store();
    let (mut window, session, project) = fixture(cx, route);
    let mut codes = Vec::<String>::new();
    let mut markers = Vec::<String>::new();
    let read_at = std::env::var("HANDOFF_READ_AT")
        .ok()
        .map(|v| v.parse::<usize>().unwrap());
    if let Some(n) = read_at {
        assert!((2..=route.len()).contains(&n));
    }
    for (i, &agent) in route.iter().enumerate() {
        let previous = route[..i].iter().rposition(|a| *a == agent);
        let code = format!("V-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let marker = format!("第{}棒存入值", i + 1);
        let read = read_at == Some(i + 1);
        let request = if i == 0 {
            "不调用工具，仅回复 OK。".to_owned()
        } else if read && agent == AgentKind::OpenCode {
            // OpenCode's execute wrapper also supports tool discovery alone.
            // Request one concrete call so the test can verify the named MCP result.
            r#"请通过 execute 执行一次 return await tools["dolina_handoff"].dolina_thread_read({action:"read",id:1}); 核对第一棒记录。只回复第一棒存入的 V- 开头的值。不要调用其他工具。"#.to_owned()
        } else if read {
            "请务必调用 dolina_thread_read，action 为 read，id 为 1，核对第一棒存入值。只回复第一棒存入的 V- 开头的值。不要调用其他工具。".to_owned()
        } else {
            format!("不使用工具，只回复第{i}棒存入的 V- 开头的值。")
        };
        let prompt = format!("{marker}是 {code}。{request}");
        let expected = if i == 0 {
            "OK"
        } else if read {
            &codes[0]
        } else {
            &codes[i - 1]
        };
        eprintln!("phase {}: {} starting", i + 1, agent.descriptor().id);
        let start = turn(
            &mut window,
            &session,
            &project,
            agent,
            &prompt,
            expected,
            false,
        );
        let meta = window.update(|_, cx| {
            let s = session.read(cx);
            if read {
                let tools = s.items[start..]
                    .iter()
                    .filter_map(|row| match &row.kind {
                        ItemKind::Tool(t) => Some(t),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert!(
                    tools
                        .iter()
                        .any(|t| t.status == agent_core::ToolStatus::Done
                            && (t.name.contains("dolina_thread_read")
                                || t.input["tool"]
                                    .as_str()
                                    .is_some_and(|n| n.contains("dolina_thread_read")))),
                    "reader not called, tools: {:?}",
                    tools.iter().map(|t| &t.name).collect::<Vec<_>>()
                );
            }
            index.load(s.summary().unwrap().id().unwrap()).unwrap()
        });
        assert_eq!(meta.handoffs.len(), i);
        assert!(meta.resume.is_some());
        let sent = sent_prompts(meta.id, i);
        assert_eq!(sent.len(), 1);
        let payload = &sent[0];
        assert!(payload.contains(&prompt));
        assert_eq!(
            payload.matches("Dolina: approved agent handoff").count(),
            usize::from(i > 0)
        );
        if let Some(h) = meta.handoffs.last() {
            assert_eq!(h.resumed_from, previous.map(|n| n + 1));
            if let Some(n) = previous {
                assert!(
                    meta.resume
                        .as_ref()
                        .unwrap()
                        .same_session(meta.handoffs[n].resume.as_ref().unwrap())
                );
            }
            let archive = std::fs::read_to_string(index.handoff_file(meta.id, i)).unwrap();
            for (n, m) in markers.iter().enumerate() {
                assert_eq!(archive.matches(m).count(), 1, "archive phase {}", n + 1);
                assert_eq!(
                    payload.matches(m).count(),
                    usize::from(previous.is_none_or(|j| n > j)),
                    "wire phase {}",
                    n + 1
                );
            }
        }
        eprintln!(
            "phase {}: from {:?}, {} bytes, reader {}",
            i + 1,
            previous.map(|n| n + 1),
            payload.len(),
            read
        );
        markers.push(marker);
        codes.push(code);
    }
    let reopened = window.update(|_, cx| {
        session.update(cx, |s, cx| s.release_if_idle(cx));
        let summary = session.read(cx).summary().unwrap();
        cx.new(|cx| Session::open(&summary, *route.last().unwrap(), Vec::new(), cx))
    });
    wait_loopback(&mut window, "route replay", |window| {
        window.update(|_, cx| !reopened.read(cx).loading && !reopened.read(cx).reading_state)
    });
    window.update(|_, cx| {
        let users = reopened
            .read(cx)
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                ItemKind::User { text } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(users.len(), route.len());
        for (text, marker) in users.iter().zip(&markers) {
            assert!(text.starts_with(marker) && !text.contains("Dolina: approved agent handoff"));
        }
    });
}
