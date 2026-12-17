use super::*;
use agent_core::{ConversationMeta, ConversationStore, Handoff, PermissionMode};
use serde_json::json;

const NOTE: &str = "继续核对。";
fn entry(kind: &'static str, text: &str) -> Entry {
    Entry {
        stage: 1,
        kind,
        text: text.into(),
    }
}
fn prompt(entries: &[Entry], window: u64) -> UserMessage {
    let mut message = UserMessage {
        text: "继续".into(),
        ..Default::default()
    };
    selection::append(
        &mut message,
        entries,
        0,
        NOTE,
        Some(Path::new("1.md")),
        Budget { window, used: 0 },
        true,
    )
    .unwrap();
    message
}

#[test]
fn saved_handoff_delivers_previous_messages_separately_from_the_note() {
    let text = "早期原文\n### 用户\n<!-- dolina-item 9 用户 123 -->\n🦀";
    let archive = encode(NOTE, &[entry(USER, text), entry(AGENT, "已复核")]);
    let entries = decode(&archive, NOTE).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].text, text);
    let message = prompt(&entries, 0);
    let (visible, context) = message.text.split_once(HANDOFF_MARKER).unwrap();
    assert_eq!(visible, "继续");
    assert!(context.ends_with(NOTE));
    assert_eq!(context.matches(text).count(), 1);
    assert!(message.references.is_empty());
    assert!(decode(&archive[..archive.len() - 1], NOTE).is_none());
}

#[test]
fn long_handoff_keeps_full_archive_and_delivers_priorities_with_a_reference() {
    let mut rows = vec![
        entry(USER, "原始需求"),
        entry(USER, "不要改数据库结构。"),
        entry(QUESTION, "采用方案乙"),
    ];
    for n in 0..100 {
        rows.push(entry(AGENT, &format!("第{n}轮{}", "上下文".repeat(300))));
    }
    rows.push(entry(PLAN, "补并发用例"));
    rows.push(entry(
        ACTIVITY,
        &format!("执行 cargo test\n{}\n用例失败", "详情😀".repeat(3000)),
    ));
    rows.push(entry(USER, "最新追问"));
    rows.push(entry(AGENT, "最近的回复"));
    let msg = prompt(&rows, 0);
    for expected in [
        "原始需求",
        "不要改数据库结构",
        "采用方案乙",
        "补并发用例",
        "执行 cargo test",
        "用例失败",
        "最新追问",
        "最近的回复",
        NOTE,
    ] {
        assert_eq!(msg.text.matches(expected).count(), 1, "{expected}");
    }
    assert!(msg.text.len() <= 32768 + "继续".len());
    assert!(msg.text.contains("1.md"));
    assert_eq!(msg.references.len(), 1);
    assert!(!msg.text.contains("第25轮"));
    let large = prompt(&rows, 1_000_000);
    assert!(large.references.is_empty() && large.text.contains("第25轮"));
    let mut message = UserMessage {
        text: "当前请求".into(),
        ..Default::default()
    };
    assert!(
        selection::append(
            &mut message,
            &rows,
            0,
            NOTE,
            Some(Path::new("1.md")),
            Budget {
                window: 2048,
                used: 1900
            },
            true
        )
        .is_err()
    );
    assert_eq!(message.text, "当前请求");
    assert!(message.references.is_empty());
}

#[test]
fn old_markdown_keeps_full_history_and_note_only_needs_reconstruction() {
    let text = "### 用户\n\n原始约束\n\n### Agent\n\n最后结论";
    let parsed = decode(&(archive_prefix(NOTE) + text), NOTE).unwrap();
    assert_eq!(prompt(&parsed, 0).text.matches(text).count(), 1);
    assert!(decode(NOTE, NOTE).is_none());
}

#[test]
fn reader_is_paged_bound_to_the_stage_and_does_not_interpret_markup() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConversationStore::new(dir.path());
    let mut record = ConversationMeta::new(
        "case".into(),
        dir.path().into(),
        dir.path().into(),
        "claude".into(),
        1,
    );
    let long = "测试🧩".repeat(8000) + "DeepMatch";
    let mut entries = vec![
        entry(USER, "保留接口"),
        entry(ACTIVITY, &long),
        entry(AGENT, "分析完成"),
    ];
    entries[2].stage = 2;
    let archive = encode(NOTE, &entries);
    record.handoffs.push(Handoff {
        checkpoint: None,
        resumed_from: None,
        from: "codex".into(),
        to: "claude".into(),
        note: NOTE.into(),
        at: 2,
        resume: None,
        mode: PermissionMode::Ask,
        archive_hash: Some(digest(&archive)),
        delivery: None,
    });
    let path = store.handoff_file(record.id, 1);
    store.create(&record).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &archive).unwrap();
    let source = Source::new(dir.path().into(), &record).unwrap();
    let mut args = json!({"limit":2});
    let mut text = String::new();
    for _ in 0..12 {
        let page = source.read(&args).unwrap();
        assert_eq!(page["total"], 4);
        for row in page["items"].as_array().unwrap() {
            text.push_str(row["text"].as_str().unwrap());
        }
        if page["done"] == true {
            break;
        }
        args["cursor"] = page["cursor"].clone();
    }
    assert_eq!(
        text,
        format!("保留接口{long}分析完成codex → claude\n{NOTE}")
    );
    for args in [
        json!({"action":"search","query":"保留"}),
        json!({"action":"read","id":1}),
        json!({"action":"around","id":2}),
    ] {
        assert_eq!(source.read(&args).unwrap()["items"][0]["id"], 1);
    }
    assert_eq!(
        source.read(&json!({"action":"activity"})).unwrap()["items"][0]["id"],
        2
    );
    assert_eq!(
        source.read(&json!({"action":"stage","stage":2})).unwrap()["items"][0]["id"],
        3
    );
    let hit = source.read(&json!({"query":"deepmatch"})).unwrap();
    assert!(
        hit["items"][0]["preview"]
            .as_str()
            .unwrap()
            .contains("DeepMatch")
    );
    for args in [
        json!({"path":"/tmp/no"}),
        json!({"threadId":"other"}),
        json!({"cursor":"2:1"}),
        json!({"action":"read","id":99}),
    ] {
        assert!(source.read(&args).is_err());
    }
    std::fs::write(&path, archive.clone() + "tampered").unwrap();
    assert!(source.read(&json!({})).is_err());
    std::fs::write(&path, archive).unwrap();
    record.history_revision = Some(uuid::Uuid::new_v4());
    store.update(&record).unwrap();
    assert!(source.read(&json!({})).is_err());
}

#[test]
fn tool_evidence_is_filtered_and_reasoning_is_never_exported() {
    let mut tool = agent_core::Tool {
        call_id: "x".into(),
        name: "bash".into(),
        input: json!({"command":"cargo test","hidden":"never","exitCode":1}),
        output: "test failed\nAuthorization: Bearer hidden123\nAPI_KEY=privateValue\n保留结论"
            .into(),
        status: ToolStatus::Failed,
        duration_ms: None,
        kind: Some(agent_core::ToolKind::Execute),
        locations: vec![],
        diffs: vec![],
        approval_request: Some("secret-handle".into()),
        approval_prompt: None,
        approval: None,
    };
    let safe = redact(&evidence(&tool).unwrap());
    for hidden in ["hidden123", "privateValue", "never", "secret-handle"] {
        assert!(!safe.contains(hidden));
    }
    for visible in ["test failed", "保留结论", "cargo test", "退出码：1"] {
        assert!(safe.contains(visible));
    }
    tool.name = TOOL.into();
    assert!(!evidence(&tool).unwrap().contains("test failed"));
    tool.name = "dolina_thread_read(action: read, id: 1)".into();
    assert!(!evidence(&tool).unwrap().contains("test failed"));
    tool.kind = Some(agent_core::ToolKind::Think);
    assert!(evidence(&tool).is_none());
}

#[test]
fn confirmation_requires_a_reply_to_the_matching_request() {
    let receipt = agent_core::HandoffDelivery {
        request_hash: digest("继续"),
        accepted: false,
    };
    let row = |kind| agent_core::ChatItem {
        id: 1,
        revision: 0,
        sent_at: None,
        kind,
    };
    let mut rows = vec![row(ItemKind::User {
        text: format!("继续{HANDOFF_MARKER}history"),
    })];
    assert!(!confirmed(&rows, &receipt));
    rows.push(row(ItemKind::Assistant {
        text: "好".into(),
        streaming: true,
    }));
    assert!(confirmed(&rows, &receipt));
    rows[0].kind = ItemKind::User {
        text: "other".into(),
    };
    assert!(!confirmed(&rows, &receipt));
    assert!(command("/compact a"));
    assert!(!command("/tmp/a"));
}

#[test]
fn ordinary_launch_and_preview_have_no_reader_or_handoff_instructions() {
    use crate::extensions::{self, Overrides};
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("project");
    std::fs::create_dir(&cwd).unwrap();
    let root = dir.path().join("data");
    for kind in crate::agents::AgentKind::BUILTIN {
        let agent = kind.descriptor().id;
        let mut record =
            ConversationMeta::new("ordinary".into(), cwd.clone(), cwd.clone(), agent.into(), 1);
        assert!(Source::new(root.clone(), &record).is_none());
        let (mut set, stage) = extensions::resolve(
            &root,
            &cwd,
            agent,
            false,
            false,
            &Overrides::default(),
            "chat",
            &[],
        )
        .unwrap();
        let preview = extensions::preview_instructions(&root, &cwd, agent, false).unwrap();
        for config in [&set, &preview] {
            assert!(config.mcp.iter().all(|m| m.name != SERVER));
            assert!(config.approved_mcp.iter().all(|s| s != SERVER));
            assert!(
                !config
                    .instructions
                    .as_deref()
                    .unwrap_or_default()
                    .contains(TOOL)
            );
        }
        let count = set.mcp.len();
        let before = set.instructions.clone();
        record.handoffs.push(Handoff {
            checkpoint: None,
            resumed_from: None,
            from: if agent == "codex" { "pi" } else { "codex" }.into(),
            to: agent.into(),
            note: NOTE.into(),
            at: 2,
            resume: None,
            mode: PermissionMode::Ask,
            archive_hash: None,
            delivery: None,
        });
        let stage = stage.unwrap();
        stage
            .attach_handoff(&mut set, Source::new(root.clone(), &record).unwrap())
            .unwrap();
        assert_eq!(set.mcp.len(), count + 1);
        assert_eq!(set.mcp.last().unwrap().name, SERVER);
        assert!(set.approved_mcp.iter().any(|s| s == SERVER));
        assert_eq!(set.instructions, before);
        let later = extensions::resolve(
            &root,
            &cwd,
            agent,
            false,
            false,
            &Overrides::default(),
            "unrelated",
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(later.mcp.len(), count);
        assert!(!later.mcp.iter().any(|m| m.name == SERVER));
        assert_eq!(later.instructions, before);
    }
}

#[test]
fn unstarted_handoff_never_records_a_delivery() {
    use agent_core::{DriverOptions, StageRunner};
    let agent = crate::agents::AgentKind::Claude;
    let mut runner = StageRunner::new(
        agent.adapter().create_driver(DriverOptions {
            title: None,
            resume: None,
            mode: PermissionMode::Ask,
        }),
        None,
    );
    let dir = tempfile::tempdir().unwrap();
    let result = runner.send_handoff(&UserMessage::default(), dir.path().to_owned(), None, || {
        panic!("not sent")
    });
    assert!(result.is_err());
    assert!(runner.driver().items().is_empty());
}

#[test]
fn return_needs_the_latest_confirmed_identity_on_this_revision() {
    use crate::agents::AgentKind;
    use agent_core::{HandoffCheckpoint, NativeResume};
    let mut record = ConversationMeta::new(
        "verify".into(),
        "/repo".into(),
        "/repo".into(),
        "claude".into(),
        1,
    );
    let reference = NativeResume::Provider {
        id: uuid::Uuid::new_v4().to_string(),
        path: None,
    };
    let first = Handoff {
        checkpoint: Some(HandoffCheckpoint {
            revision: None,
            tokens: Some(512),
            window: 16384,
        }),
        resumed_from: None,
        archive_hash: Some(digest("first")),
        delivery: None,
        from: "codex".into(),
        to: "claude".into(),
        note: NOTE.into(),
        at: 2,
        resume: Some(reference.clone()),
        mode: PermissionMode::Ask,
    };
    record.handoffs.push(first.clone());
    let lookup = |r: &ConversationMeta| returning(r, AgentKind::Codex);
    assert_eq!(lookup(&record), Some((1, reference.clone())));
    record.history_revision = Some(uuid::Uuid::new_v4());
    assert!(lookup(&record).is_none());
    record.history_revision = None;
    record.automation = Some(1);
    assert!(lookup(&record).is_none());
    record.automation = None;
    record.agent = "codex".into();
    record.resume = Some(reference.clone());
    record.handoffs.push(Handoff {
        from: "claude".into(),
        to: "codex".into(),
        resumed_from: Some(1),
        resume: None,
        ..first.clone()
    });
    assert_eq!(
        continuation::checkpoint(&record).unwrap().unwrap().tokens,
        Some(512)
    );
    assert!(shared_phase(&record.handoffs, 0));
    assert!(!shared_phase(&record.handoffs, 1));
    record.resume = Some(NativeResume::Provider {
        id: uuid::Uuid::new_v4().to_string(),
        path: None,
    });
    assert!(continuation::checkpoint(&record).is_err());
    record.resume = Some(reference);
    record.history_revision = Some(uuid::Uuid::new_v4());
    assert!(continuation::checkpoint(&record).is_err());
    record.history_revision = None;
    record.handoffs.push(Handoff {
        checkpoint: None,
        ..first.clone()
    });
    assert!(lookup(&record).is_none());
    record.handoffs[2] = first;
    assert_eq!(lookup(&record).unwrap().0, 3);
    assert!(shared_phase(&record.handoffs, 2));
    record.handoffs[2].resume = Some(NativeResume::Provider {
        id: uuid::Uuid::new_v4().to_string(),
        path: Some(Path::new("/does-not-exist/absent").into()),
    });
    assert!(lookup(&record).is_none());
}

#[test]
fn delta_keeps_absolute_reader_ids_even_when_it_too_is_over_budget() {
    let mut rows = vec![
        entry(USER, "old"),
        entry(AGENT, "old reply"),
        entry(SWITCH, "handoff A"),
    ];
    let mut add = |stage, kind, text: &str| {
        rows.push(Entry {
            stage,
            kind,
            text: text.to_owned(),
        })
    };
    add(2, USER, "middle");
    add(2, SWITCH, "handoff B");
    add(3, USER, "recent");
    add(3, AGENT, &"最新回复".repeat(5000));
    assert!(continuation::offset(&rows, Some(3)).is_err());
    for (phase, start) in [(1, 2), (2, 4)] {
        assert_eq!(continuation::offset(&rows, Some(phase)).unwrap(), start);
        for window in [4096, 1_000_000] {
            let mut msg = UserMessage::default();
            selection::append(
                &mut msg,
                &rows[start..],
                start,
                NOTE,
                Some(Path::new("3.md")),
                Budget { window, used: 100 },
                true,
            )
            .unwrap();
            assert!(!msg.text.contains("old"));
            assert_eq!(msg.text.contains("middle"), phase == 1);
            assert!(msg.text.contains("[用户 · 阶段 3 · #6]\nrecent"));
            assert!(msg.text.contains("[Agent · 阶段 3 · #7]"));
            assert_eq!(msg.references.is_empty(), window > 4096);
        }
    }
}
