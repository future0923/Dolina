//! Real CLI + real model, one test process and disposable HOME per engine.
use super::*;

#[gpui_kit::test]
#[ignore = "dev/verify-shared-models.mjs --live --development sets up an isolated project and provider"]
fn real_builtin_development(cx: &mut TestAppContext) {
    let root = PathBuf::from(std::env::var_os("DOLINA_MODEL_QA").unwrap())
        .canonicalize()
        .unwrap();
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("dolina-")
    );
    assert!(
        root.starts_with(std::env::temp_dir().canonicalize().unwrap())
            || root.starts_with("/private/tmp")
    );
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    for key in [
        "HOME",
        "CFFIXED_USER_HOME",
        "DOLINA_DATA_DIR",
        "CODEX_HOME",
        "PI_CODING_AGENT_DIR",
        "CLAUDE_CONFIG_DIR",
        "GEMINI_CLI_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "TMPDIR",
    ] {
        assert!(
            PathBuf::from(std::env::var_os(key).unwrap())
                .canonicalize()
                .unwrap()
                .starts_with(&root)
        );
    }
    let project = root.join("project").canonicalize().unwrap();
    assert!(
        project.starts_with(&root)
            && project
                .read_dir()
                .unwrap()
                .all(|e| e.unwrap().file_name() == ".git")
    );
    let agent = AgentKind::from_id(&std::env::var("DOLINA_QA_AGENT").unwrap()).unwrap();
    let files = ["alpha.py", "beta.py"];
    let numbers = [13, 29];
    for (file, n) in files.iter().zip(numbers) {
        fs::write(project.join(file), format!("# expected: {n}\nVALUE = 0\n")).unwrap();
    }
    // The same test runs against either individual patch and against the merge.
    let tests = "import unittest, alpha, beta\nclass Check(unittest.TestCase):\n    def test_values(self):\n        self.assertIn((alpha.VALUE, beta.VALUE), [(13,0), (0,29), (13,29)])\n";
    fs::write(project.join("test_values.py"), tests).unwrap();
    cx.executor().allow_parking();
    palette_host(cx);
    cx.update(|cx| {
        let runtime = AgentRuntime::probe(agent);
        assert!(runtime.binary.is_some());
        let host = cx.global_mut::<AgentHost>();
        host.catalog = crate::model_config::read(&crate::model_config::Paths::detect());
        assert!(
            host.catalog
                .providers
                .iter()
                .all(|p| p.base_url.starts_with("http://127.0.0.1:"))
        );
        host.replace(agent, runtime);
        host.set_fixture_default(agent);
        host.set_fixture_concurrency(4, 4);
        cx.set_reduce_motion(true);
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    let parent = window.update(|_, cx| {
        workspace.update(cx, |w,cx| w.crew.calls = Calls::new(true,cx));
        let parent = workspace.read(cx).focused_session(cx).unwrap();
        parent.update(cx, |s,cx| {
            if s.agent != agent { s.pick_agent(agent,cx).unwrap(); }
            let p = cx.global::<AgentHost>().catalog.provider("magpie").unwrap();
            let model = p.info(&p.models[0]);
            eprintln!("real parent {} {}", agent.descriptor().id, model.id);
            s.set_model(model,cx);
            s.set_approval(PermissionMode::AcceptEdits,cx);
            s.extension_overrides.memory_off = true;
            let prompt = concat!(
                "用 dolina-crew 的 develop_parallel 派两位成员并行开发，tests=true。",
                "第一位只把 alpha.py 的 VALUE 改为本文件注释中的整数，第二位对 beta.py 做同样修改。",
                "每人只替换数字，保留注释。不允许改测试。用 development_status 等到完成，再用编辑工具合并两份补丁。",
                "禁止使用其他委派工具，不要自行替成员实现。合并后由外部验收，不要自己运行命令，简短回复。"
            );
            assert!(s.submit(prompt.into(),crate::session::Submission::Send,project.clone(),false,cx));
        });
        parent
    });
    let mut concurrent = false;
    let mut reviewed = false;
    let mut approved = false;
    wait_model(&mut window, "two real developers", |window| {
        window.update(|window, cx| {
            window.render_frame(cx);
            let state = parent.read(cx);
            assert!(!state.gate);
            assert!(state.last_error().is_none(), "{:?}", state.last_error());
            let teams = &workspace.read(cx).crew.calls.teams;
            for team in teams {
                assert_eq!(team.members.len(), 2);
                assert_ne!(team.roots[0].path(), team.roots[1].path());
                for member in &team.members {
                    let child = member.read(cx);
                    assert_eq!(child.agent, agent);
                    assert_eq!(
                        child.cwd,
                        child
                            .development_root
                            .as_ref()
                            .unwrap()
                            .path()
                            .join("source")
                    );
                    assert_ne!(child.cwd, project);
                    if child.is_running() {
                        assert_eq!(child.mode(), PermissionMode::AcceptEdits);
                        assert!(child.inherited);
                    }
                }
                concurrent |= team.members.iter().all(|s| s.read(cx).is_running());
                reviewed |= team.exchange.is_some();
                for file in files {
                    assert!(
                        fs::read_to_string(project.join(file))
                            .unwrap()
                            .contains("VALUE = 0")
                    );
                }
            }
            let owner = state
                .request_owner()
                .map_or_else(|| parent.clone(), |(_, s)| s.clone());
            let current = owner.read(cx);
            if let Some(prompt) = current.extension_prompt() {
                let (id, allow) = (
                    prompt.id,
                    owner == parent
                        && prompt.tool == "子智能体独立测试"
                        && prompt.preview.contains("python3 -m unittest"),
                );
                eprintln!("test approval {} {allow}", prompt.tool);
                approved |= allow;
                owner.update(cx, |s, cx| s.decide_extension(id, allow, cx));
                return false;
            }
            if let Some(Pending::Approval { item_id, tool }) = current.pending() {
                let name = tool.name.split('(').next().unwrap_or("").trim();
                let allow = owner == parent
                    && [dev::TOOL, dev::STATUS, dev::HISTORY, "task_checkpoint"].contains(&name);
                eprintln!("provider approval {name} {allow}");
                owner.update(cx, |s, cx| {
                    assert!(s.answer_approval(
                        item_id,
                        if allow {
                            ApprovalChoice::Allow
                        } else {
                            ApprovalChoice::Deny
                        },
                        None,
                        String::new(),
                        cx
                    ))
                });
                return false;
            }
            if state.turns() == 0 || state.status() != Status::Idle || !teams.is_empty() {
                return false;
            }
            for item in &state.items {
                if let ItemKind::Tool(t) = &item.kind {
                    eprintln!("{} {:?}", t.name.split('(').next().unwrap_or(""), t.status);
                }
            }
            eprintln!("concurrent={concurrent} reviewed={reviewed} approved={approved}");
            let team = state
                .development_log
                .values()
                .next_back()
                .expect("no parallel delegation");
            for (_, check) in &team.progress.checks {
                eprintln!("{}", check.lines().next().unwrap_or(""));
            }
            assert!(!team.progress.failed && concurrent && reviewed && approved);
            for i in 0..2 {
                assert!(
                    team.progress
                        .checks
                        .iter()
                        .any(|(owner, check)| *owner == i && check.contains("unittest 通过"))
                );
                assert_eq!(team.progress.owners.get(files[i]), Some(&i));
            }
            true
        })
    });
    for (file, n) in files.iter().zip(numbers) {
        assert_eq!(
            fs::read_to_string(project.join(file)).unwrap().trim_end(),
            format!("# expected: {n}\nVALUE = {n}")
        );
    }
    assert_eq!(
        fs::read_to_string(project.join("test_values.py")).unwrap(),
        tests
    );
    assert!(
        Command::new("python3")
            .args(["-B", "-m", "unittest"])
            .current_dir(&project)
            .status()
            .unwrap()
            .success()
    );
}
