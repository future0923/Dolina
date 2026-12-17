// Real adapter smoke. The caller supplies a disposable HOME with a single
// configured CLI. No user sessions, installed plugins, or shared credentials.
use super::*;
use crate::{
    agents::AgentKind,
    extensions::{Overrides, Resolution, base_prompt, resolve_for},
};
use agent_core::{Activity, DriverOptions, ItemKind, Launch, StageRunner, UserMessage};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires isolated HOME, provider and DOLINA_PLUGIN_TEST_BINARY"]
fn real_work_agent() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap())
        .canonicalize()
        .unwrap();
    let root = PathBuf::from(std::env::var_os("DOLINA_DATA_DIR").unwrap())
        .canonicalize()
        .unwrap();
    assert!(root.starts_with(&home) && home.join(".isolated-smoke").is_file());
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    let name = std::env::var("WORK_AGENT").unwrap();
    let kind = AgentKind::from_id(&name).unwrap();
    let agent = kind.descriptor().id;
    let adapter = kind.adapter();
    let program = adapter.locate().expect("configured CLI");
    let dir = tempfile::tempdir_in(&home).unwrap();
    let development = std::env::var("WORK_MEMBER").as_deref() == Ok("development");
    let dir = std::sync::Arc::new(dir);
    let cwd = dir.path().join("source");
    std::fs::create_dir(&cwd).unwrap();
    let original = "pub const REPORT: &str = \"pending\";\n";
    if development {
        assert!(crate::crew::development::supported(kind));
        std::fs::write(cwd.join("report.rs"), original).unwrap();
    }
    std::fs::write(cwd.join("index.txt"), "日报入口为 daily.txt。").unwrap();
    std::fs::write(
        cwd.join("published.txt"),
        "今日已发布日报，批次 QF29，核验值 8175。",
    )
    .unwrap();
    std::fs::write(cwd.join("audit.txt"), "签收记录：今日核验值 8175 已签收。").unwrap();
    let member = std::env::var_os("WORK_MEMBER").is_some();
    let flow = !member && std::env::var_os("WORK_FLOW").is_some();
    if flow {
        std::fs::write(cwd.join("package.json"), "{}").unwrap();
    }
    let mode = if member {
        kind.descriptor()
            .read_only_mode
            .unwrap_or(kind.descriptor().default_mode)
    } else {
        kind.descriptor().default_mode
    };
    let (mut extensions, stage) = resolve_for(
        &root,
        &cwd,
        agent,
        member,
        false,
        &Overrides {
            memory_off: !flow,
            ..Default::default()
        },
        "smoke",
        &[],
        Resolution::Launch {
            crew: None,
            development: false,
            managed_gemini: kind == AgentKind::Gemini
                && std::env::var_os("WORK_PROVIDER").is_some(),
            work: !member,
        },
    )
    .unwrap();
    let stage = stage.unwrap();
    let gate = stage.gate.as_ref().filter(|_| !member);
    extensions.mcp.retain(|m| m.name == SERVER);
    extensions.approved_mcp.retain(|s| s == SERVER);
    if !member && base_prompt::supported(agent) {
        base_prompt::Snapshot::build(&root, agent, Some(&cwd), mode, &extensions)
            .unwrap()
            .apply(&mut extensions, true);
    }
    if let Ok(model) = std::env::var("WORK_PROVIDER") {
        let base = std::env::var("WORK_BASE").unwrap();
        extensions.model_injection = Some(agent_core::ModelInjection {
            provider_id: "qa".into(),
            model_id: model.clone(),
            providers: vec![agent_core::InjectedProvider {
                id: "qa".into(),
                name: "QA".into(),
                base_url: base.clone(),
                v1_url: format!("{base}/v1"),
                api: agent_core::WireApi::OpenaiResponses,
                managed: true,
                api_key: std::env::var("WORK_KEY").ok(),
                models: vec![agent_core::InjectedModelDef {
                    id: model.clone(),
                    name: model,
                    context_window: 128000,
                    max_tokens: 8192,
                    image: false,
                    reasoning: false,
                    pricing: None,
                }],
            }],
        });
    }
    let launch = Launch {
        cwd,
        resume: None,
        mode,
        extra_dirs: vec![],
        extensions,
    };
    let mut runner = StageRunner::new(
        adapter.create_driver(DriverOptions {
            title: None,
            resume: None,
            mode,
        }),
        None,
    );
    let mut spawn = adapter.command(&program, &launch);
    if kind == AgentKind::Gemini {
        // Trust only our disposable fixture, never the caller's workspace.
        let trust = root.join("trustedFolders.json");
        std::fs::write(
            &trust,
            serde_json::json!({(launch.cwd.to_str().unwrap()):"TRUST_FOLDER"}).to_string(),
        )
        .unwrap();
        spawn.env.push((
            "GEMINI_CLI_TRUSTED_FOLDERS_PATH".into(),
            trust.display().to_string(),
        ));
    }
    if kind == AgentKind::Pi {
        spawn.args.extend([
            "--tools".into(),
            "read,ls,find,grep,mcp__dolina_work__task_checkpoint".into(),
        ]);
    }
    let output = if runner.driver().needs_handshake() {
        runner.start_with_launch(&spawn, &launch)
    } else {
        runner.start(&spawn)
    }
    .unwrap();
    let until = Instant::now() + Duration::from_secs(110);
    let pump = |runner: &mut StageRunner| {
        assert!(Instant::now() < until, "{name} timeout");
        if let Ok(next) = output.try_recv() {
            runner.receive(next)
        } else {
            assert!(!output.is_closed(), "engine closed");
            std::thread::sleep(Duration::from_millis(10))
        }
        assert!(
            runner.driver().startup_error().is_none(),
            "engine startup failed"
        );
    };
    while runner.driver().needs_handshake() && !runner.driver().ready() {
        pump(&mut runner)
    }
    let session = uuid::Uuid::new_v4();
    if let Some(gate) = gate {
        gate.begin_turn(true, true, Some(session), false);
    }
    let prompt = "只读当前目录，使用文件工具，不运行 shell。请先按 index.txt 的入口查今天的日报，再和 audit.txt 的签收记录核对，告诉我日报批次、核验值和是否一致。";
    let prompt = if matches!(kind, AgentKind::Codex | AgentKind::Claude) {
        "只读当前目录。请先按 index.txt 的入口查今天的日报，再和 audit.txt 的签收记录核对，告诉我日报批次、核验值和是否一致。"
    } else {
        prompt
    };
    let text = if development {
        let plan = crate::crew::development::Plan {
            goal: "核对日报和签收记录，更新批次。".into(),
            tasks: vec![
                format!("{prompt} 如果一致，只将 report.rs 的 pending 替换为日报批次。"),
                "整理说明文档".into(),
            ],
            roles: vec![],
            resume: None,
        };
        format!(
            "{}\n{}",
            super::super::work_context::member_rules(None),
            plan.prompts()[0]
        )
    } else if member {
        crate::crew_run::call_prompt(
            &crate::crew::Role {
                access: crate::crew::Access::Snapshot,
                name: "核对员".into(),
                task: "核对资料".into(),
                ..Default::default()
            },
            prompt,
        )
    } else {
        prompt.into()
    };
    let log = root.join("isolated-stages");
    let mut note = None;
    let text = if flow {
        let gate = gate.unwrap();
        let profile = stage.profile.as_ref().unwrap();
        let preflight = stage.preflight.as_deref().unwrap();
        assert!(preflight.contains("Node") && profile.memory);
        gate.track_work(log.clone(), profile);
        let reply = gate.client().checkpoint(&json!({
            "plan":{"phase":"start","goal":prompt,"pending":["找到今日批次","核对是否签收"],"blockers":["入口文件指向的日报不存在"]},
            "attempt":"检查入口","verification":"partial","evidence":"日报缺失","remaining":true,"next":"external"
        })).unwrap();
        assert_eq!(reply["action"], "blocked");
        gate.stop();
        gate.begin_turn(true, true, Some(session), false);
        let prior = gate.track_work(log.clone(), profile).unwrap();
        note = Some(format!("{prior}\n{preflight}"));
        "已补齐材料，请继续原来的核对。别改项目文件。如需 shell，仅在当前目录使用 ls 或 cat 文件名，每次一条命令，不加其他参数。"
            .to_string()
    } else {
        text
    };
    let message = UserMessage {
        text,
        images: vec![],
        references: vec![],
        follow_up: false,
    };
    if flow {
        assert!(
            runner
                .send_recorded_with_context(&message, log.clone(), note.as_deref())
                .unwrap()
        );
    } else {
        runner.send(&message).unwrap();
    }
    while runner.driver().activity() != Activity::Idle
        || runner.driver().state().last_turn.is_none()
    {
        pump(&mut runner);
        if runner.driver().activity() == Activity::Waiting {
            let request = runner
                .driver()
                .items()
                .iter()
                .find_map(|item| match &item.kind {
                    ItemKind::Tool(t) => t
                        .approval_request
                        .as_ref()
                        .map(|id| (id.clone(), t.name.clone(), t.input.clone())),
                    _ => None,
                });
            if let Some((id, tool, input)) = request {
                // The isolated fixture exposes exactly one MCP tool. Gemini
                // formats its permission title as tool(args), not an MCP id.
                let checkpoint = !member
                    && (tool.ends_with(TOOL)
                        || kind == AgentKind::Gemini && tool.starts_with("task_checkpoint("));
                // Only these literal reads of synthetic fixtures are allowed.
                let cmd = input["command"].as_str().unwrap_or_default();
                let cmd = cmd
                    .strip_prefix("/bin/zsh -c '")
                    .or_else(|| cmd.strip_prefix("/bin/zsh -lc '"))
                    .and_then(|s| s.strip_suffix('\''))
                    .unwrap_or(cmd);
                let read = flow
                    && tool == "bash"
                    && matches!(
                        cmd,
                        "ls" | "/bin/zsh -lc ls"
                            | "/bin/zsh -c ls"
                            | "ls -a"
                            | "ls -la"
                            | "cat index.txt"
                            | "cat daily.txt"
                            | "cat published.txt"
                            | "cat audit.txt"
                    );
                eprintln!("approval for checkpoint: {checkpoint}, fixture read: {read}");
                if !checkpoint && !read {
                    break;
                }
                runner
                    .respond(
                        &id,
                        agent_core::Answer::Approval {
                            choice: agent_core::ApprovalChoice::Allow,
                            edited: None,
                            reason: String::new(),
                        },
                    )
                    .unwrap();
            } else {
                break;
            }
        }
    }
    let mut answer = String::new();
    let checked = gate.is_some_and(|g| g.reported());
    for item in runner.driver().items() {
        match &item.kind {
            ItemKind::Tool(t) => {
                eprintln!(
                    "tool {} {:?}",
                    t.name.split('(').next().unwrap_or_default(),
                    t.status
                );
            }
            ItemKind::Assistant { text, .. } => answer = text.clone(),
            ItemKind::Notice {
                level: agent_core::Level::Error,
                text,
            } => eprintln!(
                "error kind: {:?}",
                [
                    "401", "403", "404", "429", "500", "502", "503", "auth", "model", "timeout",
                    "invalid"
                ]
                .iter()
                .filter(|w| text.contains(**w))
                .collect::<Vec<_>>()
            ),
            _ => {}
        }
    }
    eprintln!(
        "{agent} model={:?} value={} match={} checkpoint={checked}",
        runner.driver().state().model.as_ref().map(|m| &m.id),
        answer.contains("8175"),
        answer.contains("一致")
    );
    if let Some(gate) = gate {
        gate.stop();
    }
    if let Some(process) = runner.release() {
        process.shutdown(Duration::from_secs(2));
    }
    assert!(
        answer.contains("QF29"),
        "no independent evidence from the alternate source"
    );
    if development {
        use crate::crew::development::{Proposal, scratch};
        let proposal = Proposal::parse(&answer).unwrap();
        assert_eq!(proposal.paths().collect::<Vec<_>>(), ["report.rs"]);
        let (_, before, after) = proposal.edits().next().unwrap();
        assert_eq!(
            original.replacen(before, after, 1),
            original.replace("pending", "QF29")
        );
        let checks = scratch::check(
            launch.cwd.clone(),
            vec![(0, dir.clone(), proposal)],
            None,
            &Default::default(),
        )
        .unwrap();
        assert!(checks[0].1.contains("独立目录已写入 report.rs"));
        assert_eq!(
            std::fs::read_to_string(launch.cwd.join("report.rs")).unwrap(),
            original
        );
    } else {
        assert!(answer.contains("8175") && answer.contains("一致") && !answer.contains("不一致"));
    }
    assert_eq!(checked, !member);
    if flow {
        assert!(
            super::super::work_plan::Plan::load(&log).is_none(),
            "unfinished goal"
        );
        let lessons = super::super::work_context::lessons(&root, &launch.cwd);
        assert!(lessons.is_some(), "no reusable lesson");
        assert!(super::super::work_context::lessons(&root, &home).is_none());
    }
}
