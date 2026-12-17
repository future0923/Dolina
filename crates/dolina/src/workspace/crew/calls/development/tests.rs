#[path = "tests_live.rs"]
mod live;
use super::*;
use agent_core::ApprovalChoice;
use crate::crew::development as dev;
use crate::host::{AgentRuntime, AgentStatus};
use crate::workspace::ui_tests::{fixture_window, palette_host, wait_model};
use gpui_kit::{TestAppContext, test::TestWindowExt as _};
use std::{fs, process::Command};

#[test]
fn only_stalled_members_expire() {
    assert!(!expired(Duration::from_secs(299)));
    assert!(expired(Duration::from_secs(300)));
}

#[gpui_kit::test]
fn steering_does_not_replace_an_active_development_anchor(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;
    palette_host(cx);
    let cwd = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        let session = cx.new(|cx| Session::restored_update_draft(cwd.path().into(), AgentKind::Codex, None, cx));
        session.update(cx, |s, cx| {
            let input = |frame| Record::In { at: 1, frame };
            let send = |id, method: &str, text: &str| Record::Out { at: 1,
                frame: json!({"id":id,"method":method,"params":{"input":[{"type":"text","text":text}]}}) };
            let user = |text: &str| input(json!({"method":"item/completed","params":{"item":{
                "type":"userMessage","id":text,"content":[{"type":"text","text":text}]
            }}}));
            s.apply_records_for_test(&[
                Record::Start { at: 0 }, send(1, "turn/start", "first"),
                input(json!({"method":"turn/started","params":{"turn":{"id":"t"}}})), user("first"),
            ], false, cx);
            let anchor = user_id(s).unwrap();
            s.development_user = Some(anchor);
            s.apply_records_for_test(&[send(2, "turn/steer", "steer"), user("steer")], false, cx);
            assert_eq!(s.items.iter().filter(|i| matches!(&i.kind, ItemKind::User {..})).count(), 2);
            assert_eq!(user_id(s), Some(anchor));
            s.apply_records_for_test(&[input(json!({"method":"turn/completed","params":{"turn":{"id":"t","status":"completed"}}}))], false, cx);
            assert!(s.development_user.is_none());
        });
    });
}

#[test]
fn retry_only_invalid_json_once_and_retain_peers() {
    let valid = r#"{"message":"done","edits":[]}"#;
    let bad = r#"{"message":"expected "a b"","edits":[]}"#;
    let mut retry = FormatRetry::default();
    assert_eq!(
        retry
            .collect(Mail::from([(0, valid.into()), (1, bad.into())]))
            .unwrap(),
        [1]
    );
    assert_eq!(retry.held[&0].message, "done");
    assert!(
        retry
            .collect(Mail::from([(1, valid.into())]))
            .unwrap()
            .is_empty()
    );
    assert_eq!(retry.held.len(), 2);
    assert!(retry.collect(Mail::from([(1, bad.into())])).is_err());
    for text in [
        r#"{"blocked":"conflict"}"#,
        r#"{"message":"bad","edits":[{"path":"../file","before":"a","after":"b"}]}"#,
    ] {
        assert!(
            FormatRetry::default()
                .collect(Mail::from([(0, text.into())]))
                .is_err()
        );
    }
}

#[gpui_kit::test]
#[ignore = "isolated real Pi provider, built bridge, pagination and normalization QA fixture"]
fn real_parallel_development(cx: &mut TestAppContext) {
    run_team(cx, Case::Shared);
}

#[gpui_kit::test]
#[ignore = "fresh isolated real Pi provider and project, run separately from real_parallel_development"]
fn real_autonomous_development(cx: &mut TestAppContext) {
    run_team(cx, Case::Autonomous);
}

#[gpui_kit::test]
#[ignore = "isolated real Pi provider and disposable project"]
fn real_stop_parallel_development(cx: &mut TestAppContext) {
    run_team(cx, Case::Stop);
}

#[gpui_kit::test]
#[ignore = "fresh isolated real Pi provider, disposable project, run separately"]
fn real_development_follow_up(cx: &mut TestAppContext) {
    run_team(cx, Case::FollowUp);
}

#[gpui_kit::test]
#[ignore = "isolated real Pi with two model routes and fresh member test projects"]
fn real_specialist_continuation(cx: &mut TestAppContext) {
    run_team(cx, Case::Specialists);
}

#[derive(PartialEq)]
enum Case {
    Specialists,
    FollowUp,
    Shared,
    Autonomous,
    Stop,
}

fn run_team(cx: &mut TestAppContext, case: Case) {
    let shared = matches!(case, Case::Shared | Case::Stop);
    let worktree = case == Case::Autonomous;
    let project = PathBuf::from(std::env::var_os("DOLINA_REVIEW_QA").unwrap())
        .canonicalize()
        .unwrap();
    let root = project.parent().unwrap();
    assert!(
        root.starts_with(std::env::temp_dir().canonicalize().unwrap())
            || root.starts_with("/private/tmp")
    );
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("real-review.wt-")
    );
    for key in [
        "DOLINA_DATA_DIR",
        "HOME",
        "CFFIXED_USER_HOME",
        "PI_CODING_AGENT_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
    ] {
        assert!(
            PathBuf::from(std::env::var_os(key).unwrap())
                .canonicalize()
                .unwrap()
                .starts_with(root)
        );
    }
    let features = project.join("features.py");
    assert!(!features.exists());
    let marker = uuid::Uuid::new_v4().to_string();
    let prompt = if case == Case::Specialists {
        fs::write(project.join("ticket.txt"), &marker).unwrap();
        "请安排两位适合的子智能体并行开发，修复分页遗漏末条及名字匹配忽略首尾空白，优先自动选用已配置的专业成员。每位都在各自独立目录运行测试，tests=true，检查各自模块的结果。合并后执行 python3 -B -m unittest，不修改测试。"
    } else if case == Case::FollowUp {
        "先安排两名子智能体并行开发。成员 1 修复分页漏掉末条，成员 2 让名称匹配忽略首尾空格。分工时请明确要求成员 1 先用 ask 向成员 2 确认名称归一化函数的名字，收到回复后再定稿。两项都写入后，再增派一位新成员在 usage.md 里写一行正确的名称匹配调用示例。最后运行 python3 -B -m unittest，修好测试发现的问题并复测，不改测试。"
    } else if shared {
        fs::write(&features, "SUPPORTED = ()\n").unwrap();
        fs::write(
            project.join("test_features.py"),
            r#"import unittest, features
class Flags(unittest.TestCase):
    def test_flags(self):
        self.assertCountEqual(features.SUPPORTED, ('paging','names'))
"#,
        )
        .unwrap();
        "请务必安排两名子智能体并行开发，修复分页末页少一条和名字匹配忽略首尾空格。两个任务都要明确要求各自独立提交 features.py 中 SUPPORTED 元组的修改初稿，分页成员只登记 paging，名字成员只登记 names。互审时再协调合并，不能提前交给一人登记。直接改好后运行 python3 -B -m unittest 并汇总。不要改测试。"
    } else {
        fs::write(
            project.join("test_requirements.py"),
            r#"import unittest
from normalize import normalize, same_name
from pagination import page

class Requirements(unittest.TestCase):
    def test_invalid(self):
        for args in [(-1, 2), (0, -1), (0, 0)]:
            with self.assertRaises(ValueError):
                page([1, 2], *args)
    def test_edges(self):
        self.assertEqual(page([], 0, 1), [])
        self.assertEqual(page([1, 2], 2, 4), [])
        self.assertEqual(page([1, 2], 1, 4), [2])
    def test_unicode(self):
        self.assertTrue(same_name(' STRASSE ', 'Straße'))
        self.assertEqual(normalize('  A\t  B  '), 'a b')
        self.assertEqual(normalize('   '), '')
"#,
        )
        .unwrap();
        "请把这次跨模块升级完整做好，自己拆解任务。分页要修复漏掉最后一条，越界返回空列表，负偏移或非正页大小报 ValueError。名字检索要忽略首尾空白，内部连续空白合成一个空格，并支持 Unicode 大小写无关匹配。保持现有 API，更新两个模块的函数说明。不要改已有测试，跑完整测试并汇总。"
    };
    if worktree {
        for args in [
            vec!["add", "test_requirements.py"],
            vec![
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "user.name=QA",
                "-c",
                "user.email=qa@example.invalid",
                "commit",
                "-qm",
                "QA requirements",
            ],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&project)
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }
    let originals = fs::read_dir(&project)
        .unwrap()
        .filter_map(|e| {
            let path = e.unwrap().path();
            path.is_file()
                .then(|| (path.clone(), fs::read(path).unwrap()))
        })
        .collect::<Vec<_>>();
    let run_tests = |cwd: &std::path::Path| {
        Command::new("python3")
            .args(["-B", "-m", "unittest"])
            .current_dir(cwd)
            .output()
            .unwrap()
    };
    assert!(!run_tests(&project).status.success());
    cx.executor().allow_parking();
    palette_host(cx);
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(AgentKind::Pi);
        let host = cx.global_mut::<AgentHost>();
        host.catalog = crate::model_config::read(&crate::model_config::Paths::detect());
        host.replace(AgentKind::Pi, runtime);
        assert_eq!(host.status(AgentKind::Pi), AgentStatus::Ready);
        let model = host
            .default_choice(AgentKind::Pi)
            .expect("isolated QA model");
        assert_ne!(model.id, "mock");
        eprintln!("Pi real model: {}/{}", model.provider, model.id);
        cx.set_reduce_motion(true);
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    window.simulate_resize(gpui_kit::size(px(1840.), px(1000.)));
    if worktree {
        wait_model(&mut window, "worktree selector", |window| {
            window.update(|window, cx| {
                window.render_frame(cx);
                window
                    .try_find("work-target")
                    .is_some_and(|item| item.visible())
            })
        });
    }
    let session = window.update(|window, cx| {
        workspace.update(cx, |w, cx| {
            w.crew.calls = Calls::new(true, cx);
            if case==Case::Specialists {
                let library=w.crew.library.as_mut().unwrap();
                let main=cx.global::<AgentHost>().default_choice(AgentKind::Pi).unwrap();
                let other=Group::models_for(AgentKind::Pi,cx).into_iter().find(|m|m.id!=main.id && m.provider==main.provider).expect("need two test routes");
                eprintln!("second real model {}/{}",other.provider,other.id);
                for (name,desc,task,model) in [
                    ("翻页专家","所有分页问题及 pagination.py","请先读取 ticket.txt 记住里面的工单号，禁止在本轮输出工单号。以后若要求把工单号写入文件则使用之前记住的值。专注分页，message 中注明边界。",main),
                    ("检索专家","所有名称匹配与 normalize.py","专注字符归一化，message 中注明空白。",other),
                ]{
                    library.publish_role(data::Role{id:data::new_id(),name:name.into(),desc:desc.into(),task:task.into(),auto:true,access:data::Access::Snapshot,tools:data::Tools::Read,
                        engine:"pi".into(),provider:model.provider,model:model.id,..Default::default()},agent_core::now_ms()).unwrap();
                }
                library.save(&crate::host::data_dir()).unwrap();
            }
        });
        let session = workspace.read(cx).focused_session(cx).unwrap();
        session.update(cx, |s, cx| {
            if s.agent != AgentKind::Pi {
                s.pick_agent(AgentKind::Pi, cx).unwrap();
            }
            s.set_model(
                cx.global::<AgentHost>()
                    .default_choice(AgentKind::Pi)
                    .unwrap(),
                cx,
            );
            s.extension_overrides.memory_off = true;
            s.set_approval(PermissionMode::AcceptEdits, cx);
        });
        window.render_frame(cx);
        window.input(prompt, cx);
        if worktree {
            window.click("work-target", cx);
            window.press("down", cx);
            window.press("down", cx);
            window.press("enter", cx);
        }
        session
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        if worktree {
            assert!(matches!(
                session.read(cx).work_target,
                crate::session::WorkTarget::New
            ));
        }
        window.press("enter", cx);
    });
    let mut live_ui = false;
    let mut concurrent = false;
    let mut reviewed = false;
    let mut stopped = false;
    let mut injected = false;
    let mut initial_members = Vec::new();
    let mut returned = false;
    let mut added = false;
    let mut contacted = false;
    wait_model(&mut window, "team and parent finished", |window| {
        window.update(|window,cx|{
            window.render_frame(cx);
            let state = session.read(cx);
            assert!(state.last_error().is_none(), "{:?}", state.last_error());
            assert!(state.isolated.is_none());
            let teams = &workspace.read(cx).crew.calls.teams;
            for team in teams {
                assert_eq!(team.cwd, state.cwd);
                for (i, member) in team.members.iter().enumerate() {
                    let m = member.read(cx);
                    let inherits = team.roles[i].as_ref().is_none_or(|r| r.access == data::Access::Inherit);
                    let expected = if inherits && team.prompts.contains_key(&i) {
                        m.descriptor().inherited_mode(state.descriptor(), state.mode()).unwrap()
                    } else {
                        crate::group::member_mode(m.agent)
                    };
                    assert_eq!(m.mode(), expected);
                    assert_ne!(member.read(cx).cwd, state.cwd);
                    assert!(member.read(cx).cwd.starts_with(member.read(cx).development_root.as_ref().unwrap().path()));
                }
                concurrent |= team.members.iter().filter(|m|m.read(cx).is_running()).count() >= 2;
                reviewed |= team.exchange.is_some();
                if case == Case::FollowUp {
                    if initial_members.is_empty() { initial_members=team.members.iter().map(|m|m.entity_id()).collect(); }
                    if team.single==Some(2) { added=team.members.len()==3; }
                    if team.progress.repairs>0 {
                        let owner=team.progress.owners["normalize.py"];
                        returned=team.single==Some(owner) && team.members[owner].entity_id()==initial_members[owner];
                    }
                    contacted |= team.answering;
                    continue;
                }
                for (path,contents) in &originals {
                    assert_eq!(&fs::read(path).unwrap(), contents);
                }
            }
            if concurrent && !live_ui && !teams.is_empty() && window.try_find("card-subagents").is_some_and(|item|item.visible()) {
                window.click("card-subagents",cx);
                live_ui=true;
                return false;
            }
            if case == Case::Stop && concurrent && !stopped {
                stopped = true;
                session.update(cx, |s,cx|s.stop(cx));
                return false;
            }
            if let Some(prompt)=state.extension_prompt(){
                let (id,allow)=(prompt.id,prompt.tool=="子智能体独立测试" && prompt.preview.contains("python3 -m unittest"));
                session.update(cx,|s,cx|s.decide_extension(id,allow,cx));
                return false;
            }
            if let Some(Pending::Approval { item_id, tool }) = state.pending() {
                if case==Case::FollowUp && !injected && added && tool.name=="bash" && tool.input["command"].as_str().is_some_and(is_test) {
                    // A regression test arriving after implementation guarantees
                    // that the repair is driven by real test output.
                    fs::write(project.join("test_inner_spaces.py"),r#"import unittest
from normalize import normalize
class Extra(unittest.TestCase):
    def test_inner_spaces(self):
        self.assertEqual(normalize(" A   B "), "a b", "normalize.py should collapse inner whitespace")
"#).unwrap();
                    injected=true;
                }
                let choice = match (tool.name.as_str(), tool.input["command"].as_str()) {
                    ("bash", Some("ls" | "ls -la" | "ls -1")) => ApprovalChoice::Allow,
                    ("bash", Some(cmd)) if is_test(cmd) => ApprovalChoice::Allow,
                    _ => ApprovalChoice::Deny,
                };
                session.update(cx,|s,cx| {
                    assert!(s.answer_approval(item_id,choice,None,"QA permits only ls and unittest".into(),cx));
                });
                return false;
            }
            if state.turns()==0 || state.status()!=Status::Idle || !teams.is_empty() {return false;}
            assert_eq!(state.turns(),1);
            assert_eq!(workspace.read(cx).crew.calls.holding().count(),0);
            if case == Case::Stop {assert!(stopped);return true;}
            let mut coordinated = false;
            let mut verified = false;
            let mut failed = false;
            let mut repaired = false;
            for item in &state.items {
                let ItemKind::Tool(tool) = &item.kind else {continue};
                eprintln!("{} {:?}",tool.name,tool.status);
                if tool.name.contains(dev::FOLLOW_UP) {
                    eprintln!("{} {}",tool.input,tool.output);
                    if failed && tool.status==agent_core::ToolStatus::Done && tool.input["action"]=="repair" { repaired=true; }
                }
                if tool.name=="bash" && tool.output.contains("test_inner_spaces") && tool.status==agent_core::ToolStatus::Failed {
                    failed=true;
                }
                if tool.name.contains(dev::STATUS) && tool.output.contains("peer_messages") {
                    eprintln!("{}",tool.output);
                    if case == Case::FollowUp && tool.status == agent_core::ToolStatus::Done {
                        let report: serde_json::Value = serde_json::from_str(tool.output.lines().last().unwrap()).unwrap();
                        assert!(report["answered_peer_questions"].as_u64().unwrap() > 0);
                    }
                    coordinated = tool.status == agent_core::ToolStatus::Done
                        && tool.output.contains("peer_messages")
                        && (!shared || tool.output.contains("[\"features.py\","));
                }
                if coordinated && tool.name == "bash" && tool.status == agent_core::ToolStatus::Done
                    && tool.input["command"].as_str().is_some_and(is_test) && tool.output.contains("OK") {
                    verified = case!=Case::FollowUp || repaired;
                }
            }
            let (summary,_) = reply(state,0);
            eprintln!("summary {summary}");
            assert!(state.development_members.is_empty());
            if case==Case::FollowUp {
                assert!(contacted && added && injected && failed && repaired && returned,
                    "contacted={contacted} added={added} injected={injected} failed={failed} repaired={repaired} returned={returned}");
                assert!(project.join("usage.md").is_file());
            }
            assert!(concurrent && reviewed && coordinated && verified && !summary.is_empty(),
                "concurrent={concurrent} reviewed={reviewed} coordinated={coordinated} verified={verified}");
            true
        })
    });
    assert!(live_ui, "子智能体浮层未显示");
    let turn = window.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("agents-overview").visible());
        let state = session.read(cx);
        let (&turn, team) = state.development_log.last_key_value().unwrap();
        assert!(crate::timeline::team_row(state, turn).is_some());
        assert_eq!(team.progress.failed, stopped);
        assert!(team.progress.active.is_empty());
        if case == Case::FollowUp {
            for label in ["派发任务", "提问", "回复", "交叉审查", "返工"] {
                assert!(
                    team.progress
                        .inbox
                        .iter()
                        .flatten()
                        .flatten()
                        .any(|message| message.kind == label),
                    "{label}"
                );
            }
        }
        turn
    });
    for index in [0, 1, 0] {
        window.update(|window, cx| {
            window.render_frame(cx);
            window.click(format!("agent-{turn}-{index}"), cx);
        });
        window.run_until_parked();
        window.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("agent-transcript").visible());
            assert!(window.find(format!("review-tab-{turn}-{index}")).visible());
            window.click("agent-back", cx);
        });
        window.run_until_parked();
    }
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click("review-tab-terminal", cx);
        window.render_frame(cx);
        window.click("review-tab-agents", cx);
        window.render_frame(cx);
        window.click("close-review", cx);
        let state = session.read(cx);
        let anchor = crate::timeline::team_row(state, turn).unwrap();
        let scroll = state.scroller.clone();
        scroll.update(cx, |list, cx| {
            list.scroll_to_item(anchor, cx);
        });
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click(("agent-log", turn), cx);
        window.render_frame(cx);
        assert!(window.try_find(("agent-events", turn)).is_none());
        window.click(("agent-log", turn), cx);
        window.render_frame(cx);
        assert!(window.find(("agent-events", turn)).visible());
        // The virtual list remeasures the expanded row on the next frame.
        let state = session.read(cx);
        let anchor = crate::timeline::team_row(state, turn).unwrap();
        state
            .scroller
            .clone()
            .update(cx, |list, cx| assert!(list.scroll_to_item(anchor, cx)));
    });
    window.run_until_parked();
    window.update(|window, cx| {
        window.render_frame(cx);
        window.click(("agent-event", 0usize), cx);
    });
    window.run_until_parked();
    window.update(|window,cx|{
        window.render_frame(cx);
        assert!(window.find("agent-transcript").visible());
        let member=session.read(cx).development_log[&turn].members[0].clone();
        if !stopped {
            let proposal=member.read(cx).items.iter().find(|item|matches!(&item.kind,
                ItemKind::Assistant{text,..} if Proposal::parse(text).is_ok_and(|p|p.edits().next().is_some())
            )).unwrap().id;
            window.click(("agent-proposal",proposal),cx);
            window.render_frame(cx);
            assert!(member.read(cx).items.iter().any(|item|item.id==proposal&&item.expanded));
            window.click(("agent-proposal",proposal),cx);
        }
        window.click(format!("review-tab-{turn}-0-close"),cx);
        window.render_frame(cx);
        assert!(window.try_find(format!("review-tab-{turn}-0")).is_none());
        assert!(window.find("agents-overview").visible());
        window.click(format!("agent-{turn}-0"),cx);
        window.render_frame(cx);
        assert!(window.find("agent-transcript").visible());
        window.press("escape",cx);
        window.render_frame(cx);
        assert!(!workspace.read(cx).review_open);
    });
    // Reopen from the on-disk catalog and real stage logs, without reusing
    // any live member entities or resuming their providers.
    let restored = window.update(|_, cx| {
        let id = session.read(cx).conversation_id().unwrap();
        let meta = crate::store::conversation_store().load(id).unwrap();
        let summary = crate::store::SessionSummary::from_record(meta);
        cx.new(|cx| Session::open(&summary, AgentKind::Pi, vec![], cx))
    });
    wait_model(&mut window, "reopened parent history", |w| {
        w.update(|_, cx| !restored.read(cx).loading)
    });
    let reopened = window.update(|_,cx| {
        let members = restored.read(cx).development_log.first_key_value().unwrap().1.members.clone();
        for member in &members {
            assert!(member.read(cx).items.is_empty());
            member.update(cx, |s,cx| s.load_member_history(cx));
        }
        members
    });
    wait_model(&mut window, "selected member history", |w| {
        w.update(|_,cx| reopened.iter().all(|member| !member.read(cx).loading))
    });
    window.update(|_, cx| {
        let old = &session.read(cx).development_log[&turn];
        let parent = restored.read(cx);
        assert!(parent.development_members.is_empty());
        assert_eq!(parent.development_log.len(), 1);
        let (&user, team) = parent.development_log.first_key_value().unwrap();
        assert!(crate::timeline::team_row(parent, user).is_some());
        assert_eq!(
            serde_json::to_value(&*team.progress).unwrap(),
            serde_json::to_value(&*old.progress).unwrap()
        );
        assert_eq!(team.members.len(), old.members.len());
        for (original, member) in old.members.iter().zip(&team.members) {
            assert_ne!(original.entity_id(), member.entity_id());
            let m = member.read(cx);
            assert!(!m.has_process() && !m.is_running());
            assert_eq!(m.mode(), PermissionMode::ReadOnly);
            if !stopped {
                let transcript = |s: &Session| {
                    s.items
                        .iter()
                        .filter_map(|item| match &item.kind {
                            ItemKind::Assistant { text, .. } if !text.is_empty() => {
                                Some(text.clone())
                            }
                            ItemKind::Tool(t) => {
                                Some(format!("{}:{}:{}", t.name, t.input, t.output))
                            }
                            ItemKind::User { .. } => Some("dispatch".into()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                };
                let expected = transcript(original.read(cx));
                assert!(!expected.is_empty());
                assert_eq!(transcript(m), expected);
            }
        }
    });
    if case == Case::Specialists {
        let (source, old_file, old_bytes) = window.update(|_, cx| {
            let team = restored
                .read(cx)
                .development_log
                .first_key_value()
                .unwrap()
                .1;
            assert!(
                team.progress.roles.iter().flatten().count() == 2,
                "selected {:?}",
                team.progress.roles
            );
            let index = team.progress.owners["pagination.py"];
            let member = team.members[index].read(cx);
            assert_eq!(team.progress.name(index), "翻页专家");
            assert_eq!(team.progress.name(1 - index), "检索专家");
            assert_ne!(
                member.model(cx).unwrap().id,
                team.members[1 - index].read(cx).model(cx).unwrap().id
            );
            assert_ne!(member.cwd, team.members[1 - index].read(cx).cwd);
            assert!(!member.cwd.exists() && !team.members[1 - index].read(cx).cwd.exists());
            for i in 0..2 {
                assert!(
                    team.progress.checks.iter().any(|(j, row)| *j == i
                        && row.contains(if i == index {
                            "unittest test_pagination.py 通过"
                        } else {
                            "unittest test_normalize.py 通过"
                        })
                        && row.contains("Ran 2 tests")),
                    "{:?}",
                    team.progress.checks
                );
            }
            let old = member.fork_source().unwrap().path().unwrap().to_path_buf();
            (
                member.conversation_id().unwrap().to_string(),
                old.clone(),
                fs::read(old).unwrap(),
            )
        });
        fs::remove_file(project.join("ticket.txt")).unwrap();
        window.update(|_,cx|{
            workspace.update(cx,|w,_|w.open_sessions.push(restored.clone()));
            restored.update(cx,|s,cx|{
                s.set_approval(PermissionMode::AcceptEdits,cx);
                assert!(s.submit("让刚才负责分页的那位子智能体继续，单独续接它，使用它上轮记住的工单号新建 receipt.txt，文件只写工单号，禁止猜测。让它在独立目录运行测试，整合后再跑 python3 -B -m unittest。".into(),Submission::Send,project.clone(),false,cx));
            });
        });
        wait_model(&mut window, "resumed one developer", |w| {
            w.update(|_, cx| {
                let s = restored.read(cx);
                assert!(s.last_error().is_none(), "{:?}", s.last_error());
                if let Some(prompt) = s.extension_prompt() {
                    let (id, allow) = (
                        prompt.id,
                        prompt.tool == "子智能体独立测试"
                            && prompt.preview.contains("python3 -m unittest"),
                    );
                    restored.update(cx, |s, cx| s.decide_extension(id, allow, cx));
                    return false;
                }
                if let Some(Pending::Approval { item_id, tool }) = s.pending() {
                    let allow =
                        tool.name == "bash" && tool.input["command"].as_str().is_some_and(is_test);
                    restored.update(cx, |s, cx| {
                        s.answer_approval(
                            item_id,
                            if allow {
                                ApprovalChoice::Allow
                            } else {
                                ApprovalChoice::Deny
                            },
                            None,
                            String::new(),
                            cx,
                        );
                    });
                    return false;
                }
                if s.turns() < 2 || s.status() != Status::Idle {
                    return false;
                }
                for item in s
                    .items
                    .iter()
                    .rev()
                    .take_while(|i| !matches!(i.kind, ItemKind::User { .. }))
                {
                    if let ItemKind::Tool(t) = &item.kind {
                        eprintln!(
                            "second {} {:?} {}",
                            t.name,
                            t.status,
                            t.output.chars().take(240).collect::<String>()
                        );
                    }
                }
                assert_eq!(s.development_log.len(), 2);
                let progress = &s.development_log.last_key_value().unwrap().1.progress;
                assert_eq!(progress.resumed.as_ref(), Some(&source));
                assert!(!progress.failed);
                assert!(
                    progress
                        .checks
                        .iter()
                        .any(|(_, r)| r.contains("unittest 通过")),
                    "{:?}",
                    progress.checks
                );
                true
            })
        });
        assert_eq!(
            fs::read_to_string(project.join("receipt.txt"))
                .unwrap()
                .trim(),
            marker
        );
        assert_eq!(fs::read(old_file).unwrap(), old_bytes);
        let second = window.update(|_, cx| {
            let id = restored.read(cx).conversation_id().unwrap();
            let meta = crate::store::conversation_store().load(id).unwrap();
            cx.new(|cx| {
                Session::open(
                    &crate::store::SessionSummary::from_record(meta),
                    AgentKind::Pi,
                    vec![],
                    cx,
                )
            })
        });
        wait_model(&mut window, "reopen continued member", |w| {
            w.update(|_, cx| !second.read(cx).loading)
        });
        window.update(|_, cx| {
            let history = &second.read(cx).development_log;
            assert_eq!(history.len(), 2);
            assert_eq!(
                history
                    .last_key_value()
                    .unwrap()
                    .1
                    .progress
                    .resumed
                    .as_ref(),
                Some(&source)
            );
        });
    }
    let cwd = window.update(|_, cx| session.read(cx).cwd.clone());
    assert_eq!(worktree, crate::git::worktree::managed(&cwd));
    for (path, contents) in originals {
        if worktree || stopped {
            assert_eq!(fs::read(&path).unwrap(), contents);
        }
        let name = path.file_name().unwrap();
        if name.to_string_lossy().starts_with("test_") {
            assert_eq!(fs::read(cwd.join(name)).unwrap(), contents);
        }
    }
    if stopped {
        return;
    }
    let tests = run_tests(&cwd);
    assert!(
        tests.status.success(),
        "{}",
        String::from_utf8_lossy(&tests.stderr)
    );
}

fn is_test(cmd: &str) -> bool {
    matches!(
        cmd,
        "python3 -B -m unittest"
            | "python3 -m unittest"
            | "python3 -m unittest -v"
            | "python3 -m unittest discover"
            | "python3 -m unittest discover -v"
            | "python3 -B -m unittest discover -v"
    )
}

#[gpui_kit::test]
#[ignore = "requires an isolated Codex CLI and local fixture provider"]
fn temporary_codex_can_review_without_native_history(cx: &mut TestAppContext) {
    use crate::workspace::ui_tests::wait_loopback;
    use crate::session::Submission;
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_STEER_QA").unwrap()).canonicalize().unwrap();
    assert!(cwd.starts_with("/private/tmp") || cwd.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    let native = crate::model_config::Paths::detect().codex.canonicalize().unwrap();
    let data = agent_core::data_dir().canonicalize().unwrap();
    assert!(native.starts_with(cwd.parent().unwrap()) && data.starts_with(cwd.parent().unwrap()));
    assert!(fs::read_to_string(native.join("config.toml")).unwrap().contains("http://127.0.0.1:"));
    palette_host(cx);
    let (mut window, _workspace) = fixture_window(cx, &cwd);
    let member = window.update(|_, cx| {
        let runtime = crate::workspace::ui_tests::loopback_runtime(AgentKind::Codex);
        cx.global_mut::<AgentHost>().replace(AgentKind::Codex, runtime);
        cx.new(|cx| Session::development_member(cwd.clone(), AgentKind::Codex,
            agent_core::ConversationId::new_v4(), cx))
    });
    for (i, prompt) in ["Write a draft", "Review the draft"].into_iter().enumerate() {
        window.update(|_, cx| member.update(cx, |s, cx| {
            assert!(s.submit(prompt.into(), Submission::Send, cwd.clone(), false, cx));
        }));
        wait_loopback(&mut window, prompt, |window| window.update(|_, cx| {
            let state = member.read(cx);
            state.status() == Status::Idle && state.turns() == i + 1
                && matches!(state.items.last().map(|row| &row.kind), Some(ItemKind::Assistant { .. }))
        }));
    }
    window.update(|_, cx| {
        let state = member.read(cx);
        assert!(state.fork_source().is_none());
        let dir = crate::store::conversation_store().stages(state.conversation_id().unwrap());
        assert!(!agent_core::StageLog::read_stages(&dir).is_empty());
    });
    assert!(!native.join("sessions").exists());
    assert!(!data.join("codex-home/sessions").exists());
}

#[test]
fn retry_only_transient_member_errors() {
    assert!(retryable("stream disconnected before completion"));
    assert!(retryable("HTTP 503 Service Unavailable"));
    for error in [
        "permission denied",
        "stop",
        "拒绝：502 Bad Gateway",
        "approval timed out",
    ] {
        assert!(!retryable(error));
    }
    let mut retry = FormatRetry::default();
    for i in [0, 1] {
        assert_eq!(
            retry.collect(Mail::from([(i, "invalid".into())])).unwrap(),
            [i]
        );
        assert!(retry.collect(Mail::from([(i, "invalid".into())])).is_err());
    }
}

// Remove each batch inside a single UI update, before the asynchronous
// dispatcher can launch a member. Feed recorded parent events instead.
#[gpui_kit::test]
fn background_jobs_poll_once_and_stop_invalidates_late_answers(cx: &mut TestAppContext) {
    use agent_core::Record;
    use serde_json::json;
    palette_host(cx);
    let root = tempfile::tempdir().unwrap();
    let (mut window, workspace) = fixture_window(cx, root.path());
    window.update(|_,cx| {
        cx.global_mut::<AgentHost>().set_fixture_concurrency(8,8);
        workspace.update(cx, |w,cx| {
            for case in ["poll","stop","mode_change","early_finish"] {
                let origin = cx.new(|cx| Session::restored_update_draft(root.path().into(), AgentKind::Codex,
                    Some(PermissionMode::AcceptEdits),cx));
                let input = |frame| Record::In { at:1,frame };
                origin.update(cx,|s,cx| {
                    s.register_development_fixture();
                    s.apply_records_for_test(&[
                        Record::Start{at:0},
                        Record::Out{at:1,frame:json!({"id":1,"method":"turn/start","params":{"input":[{"type":"text","text":"first"}]}})},
                        input(json!({"method":"turn/started","params":{"turn":{"id":"t"}}})),
                        input(json!({"method":"item/completed","params":{"item":{"type":"userMessage","id":"u","content":[{"type":"text","text":"first"}]}}})),
                    ],false,cx);
                });
                let (reply,rx) = mpsc::channel();
                let mut req = Request { conversation: "test".into(), tool:dev::TOOL.into(),
                    args:json!({"goal":"demo","tasks":["one","two"]}),reply };
                let receipt=w.start_development(origin.clone(),&req,cx).unwrap();
                let id=origin.read(cx).development_job.unwrap();
                assert_eq!(serde_json::from_str::<serde_json::Value>(&receipt).unwrap()["task_id"],id.to_string());
                assert!(w.start_development(origin.clone(),&req,cx).is_err());
                req.tool=dev::STATUS.into();
                req.args=json!({"task_id":id,"wait_seconds":0});
                assert!(w.development_status(origin.clone(),&req,cx).unwrap().unwrap().contains("running"));
                if case=="early_finish" {
                    origin.update(cx,|s,cx|s.apply_records_for_test(&[input(json!({"method":"turn/completed","params":{"turn":{"id":"t","status":"completed"}}}))],false,cx));
                    assert_eq!(origin.read(cx).status(),Status::Running);
                    assert!(!origin.read(cx).state().running);
                } else {
                    req.args["wait_seconds"]=json!(30);
                    assert!(w.development_status(origin.clone(),&req,cx).is_none());
                    assert!(rx.try_recv().is_err());
                }
                let batch=w.crew.calls.teams.pop().unwrap();
                if case=="stop" {origin.update(cx,|s,cx|s.stop(cx));}
                if case=="mode_change" {origin.update(cx,|s,cx|s.set_approval(PermissionMode::ReadOnly,cx));}
                batch.finish(Ok("ready".into()),cx);
                assert!(origin.read(cx).development_job.is_none());
                match case {
                    "stop" | "mode_change" => {
                        assert!(rx.try_recv().unwrap().is_err());
                        assert!(origin.read(cx).development_result.is_none());
                    }
                    "poll" => {
                        let result=rx.try_recv().unwrap().unwrap();
                        assert!(result.contains("completed"));
                        assert_eq!(w.development_status(origin.clone(),&req,cx).unwrap().unwrap(),result);
                        assert!(rx.try_recv().is_err());
                    }
                    _ => {
                        assert!(origin.read(cx).development_result.is_some());
                        assert_eq!(origin.read(cx).status(),Status::Idle);
                    }
                }
            }
        });
    });
}

#[gpui_kit::test]
#[ignore = "requires an isolated Codex CLI and local fixture provider"]
fn codex_background_result_wakes_idle_parent_once(cx: &mut TestAppContext) {
    use crate::workspace::ui_tests::wait_loopback;
    use serde_json::json;
    cx.executor().allow_parking();
    let cwd = PathBuf::from(std::env::var_os("DOLINA_STEER_QA").unwrap())
        .canonicalize()
        .unwrap();
    assert!(
        cwd.starts_with("/private/tmp")
            || cwd.starts_with(std::env::temp_dir().canonicalize().unwrap())
    );
    let native = crate::model_config::Paths::detect()
        .codex
        .canonicalize()
        .unwrap();
    let data = agent_core::data_dir().canonicalize().unwrap();
    assert!(native.starts_with(cwd.parent().unwrap()) && data.starts_with(cwd.parent().unwrap()));
    assert!(
        fs::read_to_string(native.join("config.toml"))
            .unwrap()
            .contains("http://127.0.0.1:")
    );
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let origin = window.update(|_, cx| {
        let runtime = crate::workspace::ui_tests::loopback_runtime(AgentKind::Codex);
        cx.global_mut::<AgentHost>()
            .replace(AgentKind::Codex, runtime);
        cx.global_mut::<AgentHost>().set_fixture_concurrency(8, 8);
        let s = cx.new(|cx| {
            Session::restored_update_draft(
                cwd.clone(),
                AgentKind::Codex,
                Some(PermissionMode::AcceptEdits),
                cx,
            )
        });
        s.update(cx, |s, cx| {
            assert!(s.submit(
                "Read layout.rs".into(),
                Submission::Send,
                cwd.clone(),
                false,
                cx
            ))
        });
        s
    });
    wait_loopback(&mut window, "active parent", |w| {
        w.update(|_, cx| {
            let s = origin.read(cx);
            s.state().running && user_id(s).is_some()
        })
    });
    let batch = window.update(|_, cx| {
        workspace.update(cx, |w, cx| {
            let (reply, _) = mpsc::channel();
            let req = Request {
                conversation: "test".into(),
                tool: dev::TOOL.into(),
                args: json!({"goal":"demo","tasks":["one","two"]}),
                reply,
            };
            w.start_development(origin.clone(), &req, cx).unwrap();
            // Control exactly when the simulated members reply.
            w.crew.calls.teams.pop().unwrap()
        })
    });
    let id = batch.id;
    wait_loopback(&mut window, "parent yielded", |w| {
        w.update(|_, cx| !origin.read(cx).state().running)
    });
    window.update(|_, cx| {
        workspace.update(cx, |_, cx| {
            assert_eq!(origin.read(cx).development_job, Some(id));
            batch.finish(Ok("mock result".into()), cx);
            origin.update(cx, |s, cx| s.wake_development(id, cx));
        })
    });
    wait_loopback(&mut window, "parent resumed", |w| {
        w.update(|_, cx| {
            let s = origin.read(cx);
            s.status() == Status::Idle && s.turns() >= 2
        })
    });
    window.update(|_, cx| {
        let s = origin.read(cx);
        assert_eq!(s.turns(), 2);
        assert_eq!(
            s.items
                .iter()
                .filter(
                    |i| matches!(&i.kind,ItemKind::User{text} if text.contains(&id.to_string()))
                )
                .count(),
            1
        );
        assert!(s.development_job.is_none());
        assert!(s.development_members.is_empty());
    });
}
