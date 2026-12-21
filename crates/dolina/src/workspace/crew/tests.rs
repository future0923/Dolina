//! Delegation through the workspace runner. The live test needs isolated
//! Pi and Codex homes with a configured provider; see `docs/multi-agent/app-runs.md`.

use super::*;
use crate::crew_run::{Plan, State as JobState, Status as RunStatus};
use crate::host::{AgentRuntime, AgentStatus};
use crate::workspace::ui_tests::{fixture_window, palette_host, wait_loopback};
use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

fn role(name: &str, engine: &str) -> data::Role {
    data::Role { id: data::new_id(), version: 1, name: name.into(), desc: format!("{name}的用途"),
        task: "按用户的请求简短作答。".into(), engine: engine.into(), saved: 1, ..Default::default() }
}

fn run_of(window: &mut VisualTestContext, workspace: &Entity<Workspace>, id: &str) -> crate::crew_run::Run {
    window.update(|_, cx| workspace.read(cx).crew.runs.journal.run(id).cloned().expect("run"))
}

fn now() -> u64 { agent_core::now_ms() }

/// Session leases still holding a slot in the run database.
fn leases(window: &mut VisualTestContext, workspace: &Entity<Workspace>) -> usize {
    window.update(|_, cx| workspace.read(cx).crew.runs.journal.held())
}

#[test]
fn temporary_roles_and_new_copies_follow_the_parent_for_every_engine() {
    for agent in AgentKind::BUILTIN {
        let mut role = delegate::temp_role(agent);
        assert_eq!(role.engine, agent.descriptor().id);
        assert!(role.temp);
        assert_eq!((role.access, role.tools), (data::Access::Inherit, data::Tools::Search));

        // Saving an old run must not carry its execution policy into the new role.
        role.access = data::Access::Input;
        role.tools = data::Tools::None;
        role.provider = "example".into();
        role.model = "custom".into();
        let saved = role.from_temporary("  整理变更。\n另附验证结果。  ");
        assert_eq!((saved.access, saved.tools), (data::Access::Inherit, data::Tools::Search));
        assert_eq!(saved.task, "整理变更。\n另附验证结果。");
        assert_eq!((saved.engine, saved.provider, saved.model), (role.engine, role.provider, role.model));
        assert!(saved.id.is_empty() && saved.name.is_empty() && !saved.temp && saved.auto);
        assert_eq!((role.access, role.tools), (data::Access::Input, data::Tools::None));
    }
}

#[gpui_kit::test]
fn temporary_mention_review_keeps_the_draft_until_confirmed(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    cx.update(|cx| cx.global_mut::<AgentHost>().replace(AgentKind::Pi,
        AgentRuntime { status: AgentStatus::Ready, ..Default::default() }));
    let (mut visual, workspace) = fixture_window(cx, cwd.path());
    let session = visual.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    for width in [1100., 510.] {
        visual.simulate_resize(gpui_kit::size(px(width), px(760.)));
        visual.update(|window, cx| workspace.update(cx, |this, cx| {
            let role = this.crew_mention_hits(&session, "pi", cx).into_iter()
                .find(|hit| hit.role.temp && hit.role.engine == "pi").unwrap().role;
            this.crew_mention_pick(&session, role, window, cx);
            this.crew_review(session.clone(), "整理变更".into(), window, cx);
        }));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("crew-review-start").visible());
            window.press("enter", cx);
            assert!(window.find("crew-review-start").visible());
            window.press("escape", cx);
            assert!(window.try_find("crew-review-start").is_none_or(|node| !node.visible()));
            let runs = &workspace.read(cx).crew.runs;
            assert!(runs.journal.runs.is_empty());
            let draft = &runs.drafts[&session.entity_id()];
            assert!(!draft.trial);
            assert_eq!(draft.plan.seats().next().unwrap().role.access, data::Access::Inherit);
        });
    }
}

#[gpui_kit::test]
fn saving_a_temporary_run_and_copying_a_project_agent_preserve_the_tasks(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    let agents = cwd.path().join(data::project::DIR);
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("writer.md"), "---\nname: writer\n---\n补齐文档。\n").unwrap();
    palette_host(cx);
    let (mut visual, workspace) = fixture_window(cx, cwd.path());
    visual.simulate_resize(gpui_kit::size(px(1100.), px(850.)));
    visual.update(|window, cx| workspace.update(cx, |this, cx| {
        assert!(this.crew.folder.is_none());
        let plan = Plan::roles(vec![delegate::temp_role(AgentKind::Pi)], false);
        let mut run = crate::crew_run::Run::new(plan, "整理变更。".into(), vec![], cwd.path().into(), None, 0, 1);
        run.begin(0, 2);
        run.finish(0, "完成", 1);
        run.advance(0);
        assert_eq!(run.status(), RunStatus::Done);
        let id = run.id.clone();
        this.crew.runs.journal.runs.push(run);
        this.crew_act(&id, runs::Act::Keep, window, cx);
    }));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("crew-role-save").visible());
        window.input("整理员", cx);
        window.click("crew-role-save", cx);
        workspace.update(cx, |this, cx| {
            this.crew_read_project(cx);
            this.crew_project_copy(0, window, cx);
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
        assert!(window.find("crew-role-save").visible());
        assert_eq!(workspace.read(cx).crew.library.as_ref().unwrap().roles().len(), 1);
        window.click("crew-role-save", cx);
        let roles = workspace.read(cx).crew.library.as_ref().unwrap().roles();
        assert_eq!(roles.len(), 2);
        for (name, task) in [("整理员", "整理变更。"), ("writer", "补齐文档。")] {
            let role = roles.iter().find(|role| role.name == name).unwrap();
            assert_eq!(role.task, task);
            assert_eq!((role.access, role.tools), (data::Access::Inherit, data::Tools::Search));
        }
    });
}

#[gpui_kit::test]
#[ignore = "requires isolated Pi and Codex CLI homes with configured model providers"]
fn live_parallel_interrupt_retry_and_main_agent_choice(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let qa = PathBuf::from(std::env::var_os("DOLINA_CREW_QA").expect("DOLINA_CREW_QA")).canonicalize().unwrap();
    assert!(qa.starts_with("/private/tmp") || qa.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    for key in ["DOLINA_DATA_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
        let dir = PathBuf::from(std::env::var_os(key).unwrap_or_else(|| panic!("{key}"))).canonicalize().unwrap();
        assert!(dir.starts_with(&qa), "{key} must be inside the QA folder");
    }
    let cwd = qa.join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let material = cwd.join("refund.md");
    std::fs::write(&material, "退款重试：失败后每次重试都生成新的幂等键。\n").unwrap();
    palette_host(cx);
    cx.update(|cx| for agent in [AgentKind::Pi, AgentKind::Codex] {
        let runtime = AgentRuntime::probe(agent);
        assert_eq!(runtime.status, AgentStatus::Ready, "{}: {:?}", agent.setup().name, runtime.error);
        cx.global_mut::<AgentHost>().replace(agent, runtime);
    });
    let (mut window, workspace) = fixture_window(cx, &cwd);
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    window.update(|_, cx| session.update(cx, |session, cx| { let _ = session.pick_agent(AgentKind::Pi, cx); }));
    let (pi, codex) = (role("核对员", "pi"), role("审查员", "codex"));
    let mut report = serde_json::Map::new();

    // 1. 指定执行: both members run at once, each answers, results go back to the conversation.
    let started = now();
    let id = window.update(|_, cx| workspace.update(cx, |this, cx| this.crew_launch(&session,
        Plan::roles(vec![pi.clone(), codex.clone()], false),
        "请阅读材料，用一句话说明这样做的风险，并在句中包含编号 K7。".into(), vec![material.clone()], cx)));
    let (mut both, mut most) = (None, 0);
    wait_loopback(&mut window, "parallel members", |window| {
        let run = run_of(window, &workspace, &id);
        if both.is_none() && run.jobs.iter().all(|job| job.state == JobState::Live) { both = Some(now() - started); }
        most = most.max(leases(window, &workspace));
        run.status() != RunStatus::Live
    });
    assert_eq!(most, 2, "each running member holds a lease in the run database");
    assert_eq!(leases(&mut window, &workspace), 0, "finished members give their leases back");
    let run = run_of(&mut window, &workspace, &id);
    assert_eq!(run.status(), RunStatus::Done, "{:?}", run.jobs.iter().map(|job| (job.state, job.note.clone())).collect::<Vec<_>>());
    assert!(both.is_some(), "the two members should run at the same time");
    for job in &run.jobs { assert!(job.out.contains("K7"), "{}: {}", job.seat.role.name, job.out); }
    assert!(run.delivered, "results reach the conversation");
    let overlap = run.jobs.iter().map(|job| job.started + job.took.unwrap_or(0)).min().unwrap()
        .saturating_sub(run.jobs.iter().map(|job| job.started).max().unwrap());
    assert!(run.jobs.iter().all(|job| job.lease.is_none()));
    report.insert("parallel".into(), serde_json::json!({
        "both_live_after_ms": both, "overlap_ms": overlap, "most_leases_held": most,
        "members": run.jobs.iter().map(|job| serde_json::json!({ "engine": job.seat.role.engine, "took_ms": job.took, "answer": job.out, "risk": job.risk })).collect::<Vec<_>>(),
    }));

    // 2. 中断 then 重试: the partial reply is not used; the retry runs a new attempt.
    let id = window.update(|_, cx| workspace.update(cx, |this, cx| this.crew_launch(&session, Plan::roles(vec![pi.clone()], false),
        "请逐行写出 1 到 80 的中文写法，每行一个，最后一行写 完成。".into(), vec![], cx)));
    wait_loopback(&mut window, "first output", |window| window.update(|_, cx| {
        let runs = &workspace.read(cx).crew.runs;
        runs.phase(&id, Some(0)) == Some("正在回答")
    }));
    window.update(|window, cx| workspace.update(cx, |this, cx| this.crew_act(&id, runs::Act::Interrupt(0), window, cx)));
    let run = run_of(&mut window, &workspace, &id);
    assert_eq!(run.jobs[0].state, JobState::Error);
    assert!(run.jobs[0].out.is_empty(), "an interrupted reply is never kept");
    let held = window.update(|_, cx| workspace.read(cx).crew.runs.holding(cx).len());
    let leased = leases(&mut window, &workspace);
    assert_eq!(leased, 1, "a stop request keeps the lease until the member exits");
    wait_loopback(&mut window, "interrupted member exit", |window| window.update(|_, cx| workspace.read(cx).crew.runs.holding(cx).is_empty()));
    assert_eq!(leases(&mut window, &workspace), 0, "the confirmed exit releases the lease");
    window.update(|window, cx| workspace.update(cx, |this, cx| this.crew_act(&id, runs::Act::Retry(0), window, cx)));
    wait_loopback(&mut window, "retry", |window| run_of(window, &workspace, &id).status() != RunStatus::Live);
    let run = run_of(&mut window, &workspace, &id);
    assert_eq!(run.status(), RunStatus::Done, "{:?}", run.jobs[0].note);
    assert_eq!(run.jobs[0].attempt, 2);
    assert!(run.jobs[0].out.contains("八十"), "{}", run.jobs[0].out);
    assert_eq!(leases(&mut window, &workspace), 0);
    report.insert("interrupt".into(), serde_json::json!({ "slots_held_right_after_interrupt": held, "leases_held_right_after_interrupt": leased, "attempts": run.jobs[0].attempt,
        "retry_took_ms": run.jobs[0].took, "retry_tail": run.jobs[0].out.lines().rev().take(2).collect::<Vec<_>>() }));

    // 3. 自主调度: the main agent (Pi here) picks among candidates or answers itself.
    let id = window.update(|_, cx| workspace.update(cx, |this, cx| this.crew_launch(&session,
        Plan::roles(vec![pi.clone(), codex.clone()], true),
        "审查员擅长找代码风险。请判断：材料里的退款重试做法是否需要审查员看一下？如果需要就调用他，并让他用一句话说明风险。".into(), vec![material.clone()], cx)));
    wait_loopback(&mut window, "main agent choice", |window| run_of(window, &workspace, &id).status() != RunStatus::Live);
    let run = run_of(&mut window, &workspace, &id);
    let lead = run.lead.clone().unwrap();
    report.insert("auto".into(), serde_json::json!({ "status": run.status().label(), "lead_state": lead.state.label(), "lead_note": lead.note,
        "called": run.jobs.iter().map(|job| job.seat.role.name.clone()).collect::<Vec<_>>(), "own_answer": lead.out,
        "answers": run.jobs.iter().map(|job| job.out.clone()).collect::<Vec<_>>(), "log": run.log }));
    assert_eq!(lead.state, JobState::Done, "{}", lead.note);
    assert!(matches!(run.status(), RunStatus::Done), "{:?}", run.jobs.iter().map(|job| job.note.clone()).collect::<Vec<_>>());
    assert_eq!(leases(&mut window, &workspace), 0, "the main agent and the members it called gave their leases back");
    std::fs::write(qa.join("crew-live-report.json"), serde_json::to_vec_pretty(&report).unwrap()).unwrap();
}

#[gpui_kit::test]
fn unusable_engines_fail_visibly_and_a_stop_keeps_the_card(cx: &mut TestAppContext) {
    let cwd = tempfile::tempdir().unwrap();
    palette_host(cx);
    let (mut window, workspace) = fixture_window(cx, cwd.path());
    let session = window.update(|_, cx| workspace.read(cx).focused_session(cx).unwrap());
    let plan = Plan::roles(vec![role("甲", "not-an-engine"), role("乙", "pi")], false);
    window.update(|window, cx| workspace.update(cx, |this, cx| {
        this.crew_attach(&session, runs::Draft { plan: plan.clone(), trial: false }, window, cx);
    }));
    let chip = window.update(|_, cx| crate::workspace::crew_chip(&workspace.downgrade(), &session, cx).map(|chip| (chip.name, chip.mode)));
    assert_eq!(chip, Some(("2 位智能体".into(), crate::crew_run::Mode::Assigned)));
    let id = window.update(|_, cx| workspace.update(cx, |this, cx| this.crew_launch(&session, plan, "检查".into(), vec![], cx)));
    window.run_until_parked();
    let run = run_of(&mut window, &workspace, &id);
    assert_eq!(run.jobs[0].state, JobState::Error);
    assert!(run.jobs[0].note.contains("不可用"), "{}", run.jobs[0].note);
    assert!(window.update(|_, cx| crate::workspace::crew_has_cards(&workspace.downgrade(), &session, cx)));
    assert_eq!(window.update(|_, cx| workspace.read(cx).crew.runs.pending()), usize::from(run.status() != RunStatus::Live));
    window.update(|window, cx| workspace.update(cx, |this, cx| this.crew_act(&id, runs::Act::Retry(0), window, cx)));
    window.run_until_parked();
    assert_eq!(run_of(&mut window, &workspace, &id).jobs[0].attempt, 2, "retry starts a new attempt");
}
