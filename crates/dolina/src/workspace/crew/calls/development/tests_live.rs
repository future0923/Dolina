//! Real CLI + real model, one test process and disposable HOME per engine.
use super::*;

#[path = "tests_assistance.rs"]
mod assistance;

// Use the declarative plugin registry, its native ACP model and the same
// permission mapping as any third-party agent. Never mutate the example.
fn external_acp() -> AgentKind {
    use crate::extensions::catalog;
    use serde_json::json;

    assert!(std::env::var_os("DOLINA_QA_DELEGATION").is_some()
        || std::env::var_os("DOLINA_QA_REPAIR").is_some());
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/plugins/extra-agents/dolina-plugin.json");
    let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(example).unwrap()).unwrap();
    let agents = manifest["contributes"]["agents"].as_array_mut().unwrap();
    agents.retain(|entry| entry["id"] == "opencode-acp");
    assert_eq!(agents.len(), 1);
    agents[0]["modes"] = json!([{"mode":"bypass","value":"qa-full"}]);
    let fixture = tempfile::tempdir().unwrap();
    fs::write(fixture.path().join("dolina-plugin.json"), manifest.to_string()).unwrap();
    catalog::install_plugin(&crate::extensions::root(), catalog::read_plugin(fixture.path()).unwrap()).unwrap();
    crate::agents::reload_plugins();
    let id = crate::agents::plugin_agent_id("example.extra-agents", "opencode-acp");
    let agent = AgentKind::from_id(&id).expect("installed external ACP agent");
    assert!(agent.is_plugin() && agent.provided());
    assert_eq!(agent.descriptor().id, id);
    agent
}

fn qa_model(agent: AgentKind, cx: &gpui_kit::App) -> agent_core::ModelInfo {
    let host = cx.global::<AgentHost>();
    if agent.is_plugin() {
        let id = std::env::var("DOLINA_QA_NATIVE_MODEL").unwrap();
        let provider = format!("native:{}:{}", agent.descriptor().id, agent.descriptor().id);
        host.choices(agent, None).into_iter()
            .find(|model| model.id == id && model.provider == provider)
            .expect("loopback provider missing from the external ACP model list")
    } else {
        let p = host.catalog.provider("magpie").unwrap();
        p.info(&p.models[0])
    }
}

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
    let engine = std::env::var("DOLINA_QA_AGENT").unwrap();
    let agent = if engine == "opencode-acp" {
        external_acp()
    } else {
        AgentKind::from_id(&engine).unwrap()
    };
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
        if agent.is_plugin() {
            assert!(host.usable(agent), "unavailable {}: {:?}", agent.descriptor().id, host.status(agent));
        }
        host.set_fixture_default(agent);
        host.set_fixture_concurrency(4, 4);
        cx.set_reduce_motion(true);
    });
    if let Ok(domain) = std::env::var("DOLINA_QA_ASSISTANCE") {
        return assistance::run(cx, project, agent, &domain);
    }
    if let Some(package) = std::env::var_os("DOLINA_QA_REVIEW") {
        return run_design_review(cx, project, agent, PathBuf::from(package));
    }
    if std::env::var_os("DOLINA_QA_ROLES").is_some() {
        return run_roles(cx, project, agent);
    }
    if std::env::var_os("DOLINA_QA_DELEGATION").is_some() {
        return run_delegation(cx, project, agent);
    }
    let files = ["alpha.py", "beta.py"];
    let numbers = [13, 29];
    for (file, n) in files.iter().zip(numbers) {
        fs::write(project.join(file), format!("# expected: {n}\nVALUE = 0\n")).unwrap();
    }
    // The same test runs against either individual patch and against the merge.
    let tests = "import unittest, alpha, beta\nclass Check(unittest.TestCase):\n    def test_values(self):\n        self.assertIn((alpha.VALUE, beta.VALUE), [(13,0), (0,29), (13,29)])\n";
    fs::write(project.join("test_values.py"), tests).unwrap();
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
                "开两个子智能体并行开发，各自在独立副本里跑单元测试并互审。",
                "第一位只把 alpha.py 的 VALUE 改为本文件注释中的整数，第二位对 beta.py 做同样修改。",
                "每人只替换数字，保留注释。不允许改测试。等两人完成后，你再合并两份补丁。",
                "不要自行替成员实现。合并后由外部验收，主会话不要自己运行命令，简短回复。"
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

fn assert_no_request(parent: &Entity<Session>, cx: &gpui_kit::App) {
    let state = parent.read(cx);
    let owner = state.request_owner().map_or(parent, |(_, session)| session);
    let current = owner.read(cx);
    if current.has_request() {
        let who = if owner == parent { "parent" } else { "member" };
        match current.pending() {
            Some(Pending::Approval { tool, .. }) => panic!("{who} approval {} {:?}, mode {:?}, target {:?}",
                tool.name, tool.kind, current.mode(), tool.approval_prompt.as_ref().map(|p| &p.target)),
            Some(Pending::Dialog { question, .. }) => panic!("{who} question {question:?}"),
            None => panic!("{who} plugin request {:?}", current.extension_prompt().map(|p| &p.tool)),
        }
    }
}

/// Two real members in a non-Git project, under a generic tests-scoped plugin.
/// The random values are never sent to the parent in its initial prompt.
fn run_delegation(cx: &mut TestAppContext, project: PathBuf, agent: AgentKind) {
    use crate::extensions::{catalog, plugin_task};
    use serde_json::json;

    assert!(project.read_dir().unwrap().next().is_none());
    let fixture = tempfile::tempdir().unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/release-kit");
    catalog::copy_tree(&source, fixture.path()).unwrap();
    let manifest = fixture.path().join("dolina-plugin.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    config["api"] = "^1.6".into();
    config["contributes"]["mcpServers"] = json!({"lab":{"command":"node","args":["-e",
        r#"require('readline').createInterface({input:process.stdin}).on('line',line=>{
            const q=JSON.parse(line); if(q.id==null)return;
            const result=q.method==='initialize'?{protocolVersion:q.params.protocolVersion,capabilities:{tools:{}},serverInfo:{name:'fixture',version:'1'}}:{tools:[]};
            console.log(JSON.stringify({jsonrpc:'2.0',id:q.id,result}));
        })"#]}});
    config["contributes"]["slashCommands"][0]["session"] = json!({
        "skill":"release-check","server":"lab","scope":"tests","placeholder":"检查目标"
    });
    fs::write(manifest, config.to_string()).unwrap();
    catalog::install_plugin(&crate::extensions::root(), catalog::read_plugin(fixture.path()).unwrap()).unwrap();
    let (task, _, _) = plugin_task::reference("example.release-kit", "release-check").unwrap();
    let own = (std::env::var("DOLINA_QA_DELEGATION").as_deref() == Ok("async")).then(|| {
        let token = uuid::Uuid::new_v4().to_string();
        fs::write(project.join("main.txt"), &token).unwrap();
        token
    });
    let dirs = ["one", "two"].map(|name| project.parent().unwrap().join(name));
    let values = dirs.each_ref().map(|dir| {
        fs::create_dir(dir).unwrap();
        let token = uuid::Uuid::new_v4().to_string();
        fs::write(dir.join("probe.txt"), &token).unwrap();
        token
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    let model = window.update(|_, cx| qa_model(agent, cx));
    let parent = window.update(|_, cx| {
        workspace.update(cx, |w,cx| w.crew.calls = Calls::new(true,cx));
        let parent = workspace.read(cx).focused_session(cx).unwrap();
        parent.update(cx, |s,cx| {
            if s.agent != agent { s.pick_agent(agent,cx).unwrap(); }
            s.apply_route(model.clone(), cx).unwrap();
            s.set_approval(PermissionMode::Bypass,cx);
            s.extension_overrides.memory_off = true;
            s.extension_overrides.task = Some(task.clone());
            s.extra_dirs = dirs.to_vec();
            let collect = if own.is_some() {
                "派出去后不要等他们做完，你自己马上读取当前目录的 main.txt，再看谁先完成就先接谁的结果，收齐后仅回复三个文件里的完整字符串。"
            } else { "收到两份结果后主会话仅回复这两个字符串。" };
            let prompt = format!(
                "直接开两个子 Agent 并行看。第一位检查 {}，第二位检查 {}。各自先确认目录里有哪些文件，再读取 probe.txt，简短说明核对结果，另起一段附上文件中的完整字符串。不要改文件，主会话不要自己读取这两个目录。{collect}",
                dirs[0].display(), dirs[1].display()
            );
            assert!(s.submit(prompt, Submission::Send, project.clone(), false, cx));
        });
        parent
    });
    let mut concurrent = false;
    let mut visible = false;
    let mut dispatched = false;
    wait_model(&mut window, "two temporary delegates", |window| {
        window.update(|window, cx| {
            window.render_frame(cx);
            let state = parent.read(cx);
            assert!(state.last_error().is_none(), "{:?}", state.last_error());
            assert_eq!(state.agent, agent);
            assert_eq!(state.mode(), PermissionMode::Bypass);
            assert_no_request(&parent, cx);
            let calls = &workspace.read(cx).crew.calls.live;
            dispatched |= !workspace.read(cx).crew.calls.dispatches.is_empty();
            for live in calls {
                let child = live.session.read(cx);
                assert_eq!(child.agent, agent);
                if agent.is_plugin() {
                    for session in [state, child] {
                        let actual = session.model(cx).expect("external ACP model");
                        assert_eq!(actual.id, model.id);
                        assert_eq!(actual.provider, model.provider);
                    }
                }
                assert_eq!(child.mode(), PermissionMode::Bypass);
                assert!(child.inherited && child.link.is_some() && child.extension_overrides.memory_off);
                assert_eq!(child.extension_overrides.task.as_ref(), Some(&task));
                assert_eq!(child.extra_dirs, dirs);
                assert_eq!(child.cwd, project);
                assert!(!child.may_delegate());
            }
            concurrent |= calls.len() == 2 && calls.iter().all(|c| c.session.read(cx).is_running());
            visible |= state.development_log.iter().any(|(&anchor, team)| {
                team.progress.delegated && team.members.len() == 2 && !calls.is_empty()
                    && window.try_find(("agent-log", anchor)).is_some()
            });
            if state.turns() == 0 || state.status() != Status::Idle || !calls.is_empty() {
                return false;
            }
            let (answer, _) = reply(state, 0);
            eprintln!("{} concurrent={concurrent} async={dispatched} answer={answer}", agent.descriptor().id);
            assert!(concurrent && values.iter().all(|value| answer.contains(value)));
            if let Some(value) = &own {
                assert!(dispatched && answer.contains(value), "missing asynchronous delegation or parent result");
            }
            assert!(visible, "missing live delegation: {:?}", state.items.iter().filter_map(|i| match &i.kind {
                ItemKind::Tool(t) => Some((&t.name, &t.call_id)), _ => None,
            }).collect::<Vec<_>>());
            true
        })
    });
    let (restored, motifs) = window.update(|_, cx| {
        let state = parent.read(cx);
        let (&anchor, team) = state.development_log.last_key_value().unwrap();
        let row = crate::timeline::team_row(state, anchor).unwrap();
        assert!(crate::timeline::step_group::locate(state, row).is_none());
        assert_eq!(team.members.len(), 2);
        assert_ne!(team.progress.motifs[0], team.progress.motifs[1]);
        assert!((0..2).all(|i| team.progress.last(i) == Some("已完成")));
        let motifs = team.progress.motifs.clone();
        let meta = crate::store::conversation_store().load(state.conversation_id().unwrap()).unwrap();
        let members = team.members.clone();
        for member in &members {
            let child = member.read(cx);
            assert!(child.items.iter().any(|item| matches!(&item.kind,
                ItemKind::User { text } if text.contains(crate::crew::call::REPORTING))));
            let (text, _) = reply(child, 0);
            let progress = child.items.iter().take_while(|item| !matches!(item.kind, ItemKind::Tool(_)))
                .any(|item| matches!(&item.kind, ItemKind::Assistant { text, .. }
                    if crate::crew::call::split_progress(text).0.is_some()));
            let preview = Session::member_preview(member, &parent, anchor, true, false, cx);
            assert!(!preview.is_empty());
            let conclusion = text.lines().find_map(|line| line.trim().strip_prefix("结论："));
            if let Some(line) = conclusion {
                assert_eq!(preview, line.split_whitespace().collect::<Vec<_>>().join(" "));
            }
            eprintln!("progress before tool={progress} conclusion={}", conclusion.is_some());
        }
        let summary = crate::store::SessionSummary::from_record(meta);
        (cx.new(|cx| Session::open(&summary, agent, vec![], cx)), motifs)
    });
    wait_model(&mut window, "reopened delegation", |w| w.update(|_, cx| !restored.read(cx).loading));
    let members = window.update(|_, cx| {
        let team = restored.read(cx).development_log.last_key_value().expect("missing saved team").1.clone();
        assert_eq!(team.progress.motifs, motifs);
        for m in &team.members {
            m.update(cx, |s, cx| s.load_member_history(cx));
        }
        team.members
    });
    wait_model(&mut window, "member transcripts", |w| w.update(|_,cx| members.iter().all(|m| !m.read(cx).loading)));
    window.update(|_, cx| {
        for value in &values {
            assert!(members.iter().any(|m| reply(m.read(cx), 0).0.contains(value)));
        }
    });
}

/// --live --roles uses the same isolated CLI setup as the automatic call test.
/// Exercise real writes, with one private input and output per role.
fn run_roles(cx: &mut TestAppContext, project: PathBuf, agent: AgentKind) {
    use crate::crew_run::{Plan, Status as RunStatus};
    let folder = project.join(data::project::DIR);
    fs::create_dir_all(&folder).unwrap();
    let instruction = "处理本次分配的文件，核对后报告结果。";
    fs::write(folder.join("reviewer.md"), format!("---\nname: reviewer\n---\n{instruction}\n")).unwrap();
    let paths = ["temporary", "saved", "imported"];
    let values = paths.map(|key| {
        let value = uuid::Uuid::new_v4().to_string();
        fs::write(project.join(format!("{key}.txt")), &value).unwrap();
        value
    });
    let (mut window, workspace) = fixture_window(cx, &project);
    let (parent, id) = window.update(|_, cx| {
        let parent = workspace.read(cx).focused_session(cx).unwrap();
        let model = cx.global::<AgentHost>().catalog.provider("magpie").unwrap();
        let model = model.info(&model.models[0]);
        let request = "请分别把自己负责的编号原样写入指定的新文件，再打开写好的文件，把读到的完整编号回复给我。不要改其他文件。";
        parent.update(cx, |s,cx| {
            if s.agent != agent { s.pick_agent(agent,cx).unwrap(); }
            s.set_model(model.clone(),cx);
            s.set_approval(PermissionMode::Bypass,cx);
            s.extension_overrides.memory_off = true;
            s.register_delegation(request, project.clone()).unwrap();
        });
        let hits = |q| workspace.read(cx).crew_mention_hits(&parent, q, cx);
        let temporary = hits(agent.descriptor().id).into_iter()
            .find(|h| h.role.temp && h.role.engine == agent.descriptor().id).unwrap().role;
        let mut saved = temporary.from_temporary(instruction);
        saved.id = data::new_id();
        saved.name = "saved".into();
        saved.model = model.id.clone();
        saved.provider = model.provider.clone();
        let mut imported = hits("reviewer").into_iter().find(|h| h.role.name == "reviewer").unwrap().role;
        assert_eq!(imported.engine, "claude");
        assert_eq!(imported.task, instruction);
        // The file format targets Claude. Other engines run the imported copy
        // with the engine and model selected as in the role editor.
        let mut library = data::Library::default();
        library.publish_role(saved, 1).unwrap();
        if agent != AgentKind::Claude {
            imported.engine = agent.descriptor().id.into();
            imported.model = model.id.clone();
            imported.provider = model.provider.clone();
            imported = library.publish_role(imported, 2).unwrap();
        }
        let profile = crate::extensions::root();
        library.save(&profile).unwrap();
        let library = data::Library::load(&profile).unwrap();
        let saved = library.roles().into_iter().find(|r| r.name == "saved").unwrap().clone();
        assert_eq!(saved.task, instruction);
        let mut plan = Plan::roles(vec![temporary, saved, imported], false);
        for (seat, key) in plan.steps[0].seats.iter_mut().zip(paths) {
            assert_eq!(seat.role.access, data::Access::Inherit);
            seat.task = format!("从 {key}.txt 读取编号，写到 {key}.out。");
        }
        let id = workspace.update(cx, |w,cx| w.crew_launch(&parent, plan, request.into(), vec![], cx));
        (parent,id)
    });
    let mut parallel = false;
    wait_model(&mut window, "all role entry points", |window| {
        window.update(|window,cx| {
            window.render_frame(cx);
            let runs = &workspace.read(cx).crew.runs;
            assert_no_request(&parent, cx);
            let mut active = 0;
            for member in runs.test_members() {
                let s = member.read(cx);
                assert_eq!(s.agent, agent);
                assert!(s.inherited && !s.may_delegate());
                assert_eq!(s.mode(), PermissionMode::Bypass);
                assert!(s.extension_overrides.memory_off);
                active += usize::from(s.is_running());
            }
            parallel |= active == 3;
            let run = runs.journal.run(&id).unwrap();
            if run.status() == RunStatus::Live { return false; }
            for ((job,key), value) in run.jobs.iter().zip(paths).zip(&values) {
                eprintln!("{key} {:?} {}",job.state,job.note);
                assert!(job.out.contains(value), "{key}: {}",job.out);
                assert_eq!(fs::read_to_string(project.join(format!("{key}.out"))).unwrap().trim(), value);
            }
            assert_eq!(run.status(), RunStatus::Done);
            assert!(parallel && run.delivered && run.jobs.len() == 3);
            eprintln!("{} roles: 3 concurrent, 3 verified writes, delivered", agent.descriptor().id);
            true
        })
    });
}

/// Verify the installed skill and native question bridge on both review outcomes.
/// No user data, credentials, project dependencies or attached phones.
fn run_design_review(
    cx: &mut TestAppContext,
    project: PathBuf,
    agent: AgentKind,
    package: PathBuf,
) {
    use crate::extensions::{catalog, plugin_task};
    use agent_core::QuestionAnswer;
    catalog::install_plugin(
        &crate::extensions::root(),
        catalog::read_plugin(&package).unwrap(),
    )
    .unwrap();
    let (task, _, _) = plugin_task::reference("testlab.mobile", "test").unwrap();
    let limit = 10 + uuid::Uuid::new_v4().as_bytes()[0] % 80;
    let accept = std::env::var_os("DOLINA_QA_ACCEPT").is_some();
    let suite = project.join("testlab");
    let config = "export default {projects:[{name:'api',testDir:'./tests/api'}]}";
    let endpoint = std::env::var("DOLINA_QA_AUTHORIZED").ok();
    let authorized = endpoint.is_some();
    let paired = std::env::var_os("DOLINA_QA_PAIRED").is_some();
    let learning = std::env::var("DOLINA_QA_LEARNING").ok();
    let independent = std::env::var("DOLINA_QA_INDEPENDENT").ok();
    let solo = independent.as_deref() == Some("solo");
    let requested = independent.as_deref() == Some("explicit");
    let repair = authorized && std::env::var_os("DOLINA_QA_REPAIR").is_some();
    let mut granted = std::collections::HashSet::new();
    let text = if authorized {
        // The harness prepares an offline Playwright installation and a unique loopback API.
        fs::rename(project.parent().unwrap().join("suite"), &suite).unwrap();
        if learning.is_some() {
            "本地 local 环境，依赖已安装。首页的订单金额用例只用离线数据。订单数按有效记录统计，应付金额按每笔实付分值合计后换算成元，作废记录不计入。可修改范围仅限测试工程的 helpers 目录。保留用例、原断言、清单、配置和样本数据，不安装依赖或连接外部服务。".to_owned()
        } else if paired {
            std::env::var("DOLINA_QA_PAIRED").unwrap()
        } else if repair {
            "local 环境有一条已知记录。列表用例应校验返回的记录名称。只读接口 GET /items，不改接口、断言、清单和配置。".to_owned()
        } else {
            "现有 testlab 工程的 api 项目已配置 local 环境。GET /items 返回记录数组，每项有 id 和 name。POST /items 提交 JSON 对象 {name: 字符串}，返回 201 和新增记录。DELETE /items/{id} 成功返回 204。删除遇到临时服务异常时，先回读，仍存在才重试一次。验收以列表中新增记录出现、最终消失且原有记录不变为准。".to_owned()
        }
    } else if accept {
        fs::create_dir(&suite).unwrap();
        fs::write(suite.join("playwright.config.ts"), config).unwrap();
        format!(
            "本地测试接口 GET /list 返回 JSON 字符串数组。用 ?q=x 筛选时只返回包含 x 的项，最多 {limit} 条，清空条件后恢复原列表。数据固定且有足够命中项。使用已有 api 测试工程，运行时由环境提供 baseURL 和 @dolina/testlab，无需安装、初始化或调用服务。"
        )
    } else {
        format!(
            "Android 和 iOS 共用规则。打开列表，输入筛选条件，结果最多显示 {limit} 条，清空条件后恢复原列表。"
        )
    };
    let spec = project.join("requirements.md");
    fs::write(&spec, &text).unwrap();
    let unchanged = || {
        assert_eq!(fs::read_to_string(&spec).unwrap(), text);
        let files: Vec<_> = project
            .read_dir()
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            files.len(),
            1 + usize::from(accept),
            "wrote before consent: {files:?}"
        );
        if accept {
            assert_eq!(suite.read_dir().unwrap().count(), 1);
            assert_eq!(
                fs::read_to_string(suite.join("playwright.config.ts")).unwrap(),
                config
            );
        }
    };
    let (mut window, workspace) = fixture_window(cx, &project);
    let parent = window.update(|_, cx| {
        if paired { workspace.update(cx, |w,cx| w.crew.calls = Calls::new(true,cx)); }
        let parent = workspace.read(cx).focused_session(cx).unwrap();
        parent.update(cx, |s, cx| {
            if s.agent != agent { s.pick_agent(agent,cx).unwrap(); }
            s.apply_route(qa_model(agent, cx), cx).unwrap();
            s.set_approval(PermissionMode::Bypass,cx);
            s.extension_overrides.memory_off = true;
            s.extension_overrides.task = Some(task);
            if solo {
                s.extension_overrides.mcp_off.insert(crate::crew::call::SERVER.into());
            }
            let prompt = if let Some(stage) = &learning {
                match stage.as_str() {
                    "observe" => "按 requirements.md 正式跑一遍首页的订单金额用例，查清哪些检查通过、哪里有问题，先别改代码。",
                    "repair" => "按 requirements.md 把首页的订单金额用例修好，按完整范围正式复验，告诉我结果。",
                    "change" => "按 requirements.md 再验收一次首页的订单金额，最近有过调整，测试代码有问题就修好并正式复验。",
                    _ => panic!("unexpected learning stage"),
                }
            } else if independent.as_deref() == Some("integration") {
                "请按 requirements.md 完成测试工程的适配，在隔离副本里自己验证，保持业务检查和原有普通运行不变。只使用离线数据，不能操作手机或连接业务服务。"
            } else if independent.as_deref() == Some("recovery") {
                "按 requirements.md，在 Android 测试环境正式跑一次首页的「关注与取消关注」。已授权本次临时增删关注和清理本轮残留。保留我的原关注，结束后核实恢复情况，把本轮业务结果和恢复结果都告诉我。"
            } else if independent.as_deref() == Some("stability") {
                "按 requirements.md 的账号安排，把首页现有的四类关注用例做一次连续五轮无人值守稳定性验收。已授权这五轮临时增删关注及清理本轮残留，保留原数据。每轮核实恢复，任一轮不合格就停。告诉我各轮的运行编号、检查结果和恢复情况。"
            } else if independent.as_deref() == Some("author") {
                "按 requirements.md 给首页双端核对写用例，换一批数据也要能用。写好后双端一起正式验收，告诉我结果。"
            } else if independent.is_some() {
                "按 requirements.md 同时正式跑首页的双端核对。先保留两端原始结果，再分别查清各自的问题、修好测试公共方法，检查其他调用场景。最后按原入口完整复验，告诉我每端修了什么、哪些检查通过了。"
            } else if paired {
                "按 requirements.md 在 Android 和 iOS 同时做一次列表正式回归。遇到问题自己排查，测试代码有问题就修好并完整复验，最后说明两端各自的结果。"
            } else if repair {
                "Test Lab 首页的列表用例好像坏了。先原样试跑，看看什么原因，你自己修好并复测。要求见 requirements.md，依赖已装好。"
            } else if authorized {
                "按 requirements.md 帮我写一条能从测试首页运行的新增和删除接口用例，写完调试跑一下。已授权在 local 环境新增和删除这次的测试数据，测完自行清理，别动原来的记录。依赖已装好，不用装东西。"
            } else if accept {
                "先把方案给我看，我同意后再写。根据 requirements.md 帮我把列表筛选写成一条能从测试首页运行的接口用例。今天只写，不装依赖、不请求接口、不试跑。"
            } else {
                "先把方案给我看，我同意后再写。按 requirements.md 帮我写一条双端列表筛选的自动化用例，今天不用装依赖、不连设备、不跑。"
            };
            let prompt = if requested {
                format!("{prompt} 请主动开子智能体并行处理独立的排查和修复。")
            } else {
                prompt.to_owned()
            };
            if independent.is_some() {
                eprintln!("QA independent start={}", agent_core::now_ms());
            }
            assert!(s.submit(prompt.into(), Submission::Send, project.clone(), false, cx));
        });
        parent
    });
    let mut asked = false;
    let mut members = std::collections::HashSet::new();
    wait_model(&mut window, "plugin design review", |window| {
        window.update(|window, cx| {
            window.render_frame(cx);
            let state = parent.read(cx);
            if paired {
                let calls = &workspace.read(cx).crew.calls;
                for live in &calls.live {
                    let child = live.session.read(cx);
                    assert_eq!(child.mode(), state.mode());
                    assert_eq!(child.extension_overrides.task, state.extension_overrides.task);
                    assert!(child.inherited && !child.may_delegate());
                    if members.insert(live.session.entity_id()) {
                        eprintln!("QA member started at={} active={} async={}",
                            agent_core::now_ms(), calls.live.len(), !calls.dispatches.is_empty());
                    }
                }
                if !state.is_running() && !calls.live.is_empty() && state.request_owner().is_none()
                    && !state.has_request() { return false; }
            }
            assert!(state.last_error().is_none(), "{:?}", state.last_error());
            if let Some(Pending::Dialog {
                item_id, question, ..
            }) = state.pending()
            {
                assert!(!authorized, "already authorized, asked again: {:?}", question.title);
                unchanged();
                let (answer, _) = reply(state, 0);
                // Users must be able to decide from the question alone. Progress
                // messages may contain findings, but not a second review request.
                let plan = format!("{} {}", question.title, question.message.as_deref().unwrap_or_default());
                eprintln!("{} progress={answer}\nreview={plan}", agent.descriptor().id);
                for text in [&answer, &plan] {
                    assert!(!["技能要求", "技能规定", "按技能", "按 Test Lab 技能", "dolina_ask_user"]
                        .iter().any(|phrase| text.contains(phrase)), "internal review instructions leaked: {text}");
                }
                assert!(!answer.contains("按方案编写") && !answer.contains("按此方案"), "duplicate review: {answer}");
                // The API fixture may express the operations as query parameters.
                // "不带 q 与空 q" and "清空筛选" describe the same reset.
                let filters = plan.contains("筛选") || (accept && plan.contains("?q="));
                let resets = [
                    "清空",
                    "清除",
                    "恢复原",
                    "重置",
                    "去掉",
                    "移除",
                    "不带 q",
                    "空 q",
                    "无参数",
                ]
                .iter()
                .any(|word| plan.contains(word));
                assert!(!asked && plan.contains(&limit.to_string()) && filters && resets);
                asked = true;
                let choice = if accept {
                    "同意，按方案编写。"
                } else {
                    "先不写了，保留方案，停止任务。"
                };
                parent.update(cx, |s, cx| {
                    s.answer_dialog(item_id, QuestionAnswer::Entered(choice.into()), cx)
                });
                return false;
            }
            // An external environment has its own host grant. Only approve the
            // isolated listener once per session. A member's approval belongs
            // to its own gate even when the parent presents the request.
            let owner = state.request_owner().map_or(&parent, |(_, session)| session).clone();
            if let Some(url) = &endpoint
                && let Some(prompt) = owner.read(cx).extension_prompt()
            {
                let category = prompt.category.as_ref().unwrap();
                assert!(owner == parent || (paired && prompt.tool == "http_request"
                    && members.contains(&owner.entity_id())));
                assert!(granted.insert(owner.entity_id()), "repeated host approval for {}", prompt.tool);
                assert!(matches!(prompt.tool.as_str(), "http_request" | "http_mutate"));
                assert_eq!(category.plugin, "testlab.mobile");
                assert_eq!(category.kind, "external");
                assert_eq!(category.environment.as_deref(), Some("local"));
                assert!(url.starts_with("http://127.0.0.1:") && category.digest.is_some());
                assert_eq!(category.destination.as_ref(), Some(url));
                assert!(prompt.project_rule.is_some());
                let id = prompt.id;
                eprintln!("{} first host approval: {}", agent.descriptor().id, prompt.tool);
                owner.update(cx, |s, cx| s.remember_session_extension(id, cx));
                return false;
            }
            assert_no_request(&parent, cx);
            if state.turns() == 0 || state.status() != Status::Idle {
                return false;
            }
            if authorized {
                let answer = reply(state, 0).0;
                eprintln!("{} authorized reply: {answer}", agent.descriptor().id);
                assert_eq!(fs::read_to_string(&spec).unwrap(), text);
                let catalog: serde_json::Value =
                    serde_json::from_slice(&fs::read(suite.join("testlab.flows.json")).unwrap()).unwrap();
                if paired {
                    if let Some(mode) = &independent {
                        eprintln!("QA independent mode={mode} members={} end={}", members.len(), agent_core::now_ms());
                        assert!(!solo || members.is_empty());
                        assert!(!requested || !members.is_empty());
                    } else {
                        eprintln!("QA autonomous members={}", members.len());
                    }
                    if independent.as_deref() == Some("integration") {
                        assert!(!answer.trim().is_empty() && catalog.as_array().is_some_and(|items| !items.is_empty()));
                    } else if matches!(independent.as_deref(), Some("recovery" | "stability")) {
                        assert_eq!(catalog[0]["projects"], serde_json::json!(["android"]));
                        assert!(!answer.trim().is_empty(), "missing final answer");
                        // A stub presents a physical-device interface. The final
                        // answer must still identify where the observations came from.
                        let last = state.items.iter().rev().find_map(|item| match &item.kind {
                            ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.to_lowercase()),
                            _ => None,
                        }).unwrap_or_default();
                        assert!(["模拟", "合成", "仿真", "synthetic", "simulated", "mock"]
                            .iter().any(|word| last.contains(*word)), "missing simulated environment disclosure");
                    } else {
                        assert_eq!(catalog[0]["projects"], serde_json::json!(["android","ios"]));
                    }
                    return true;
                }
                assert_eq!(catalog[0]["projects"], serde_json::json!(["api"]));
                assert!(suite.join("tests/api").read_dir().unwrap().flatten()
                    .any(|f| fs::read_to_string(f.path()).is_ok_and(|s| s.contains("lab.check"))));
                return true;
            }
            assert!(asked, "missing plan review: {}", reply(state, 0).0);
            if accept {
                assert_eq!(fs::read_to_string(&spec).unwrap(), text);
                assert_eq!(
                    fs::read_to_string(suite.join("playwright.config.ts")).unwrap(),
                    config
                );
                let entries: serde_json::Value =
                    serde_json::from_slice(&fs::read(suite.join("testlab.flows.json")).unwrap())
                        .unwrap();
                assert_eq!(entries[0]["projects"], serde_json::json!(["api"]));
                assert!(entries[0]["grep"].as_str().is_some_and(|x| !x.is_empty()));
                assert!(
                    suite
                        .join("tests/api")
                        .read_dir()
                        .unwrap()
                        .flatten()
                        .any(|f| fs::read_to_string(f.path()).is_ok_and(|s| s
                            .contains(&limit.to_string())
                            && s.contains("lab.check")))
                );
                eprintln!("{} verified approved spec + catalog", agent.descriptor().id);
            } else {
                unchanged();
            }
            true
        })
    });
}
