//! Run only with an isolated HOME, disposable Pi config and a real model.
use agent_core::{
    Activity, AgentAdapter, DriverOptions, ExtensionSet, ItemKind, Launch, PermissionMode,
    StageRunner, UserMessage,
};
use agent_pi::PI;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[test]
#[ignore = "uses a real configured Pi provider in an isolated home"]
fn real_runtime_search() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap())
        .canonicalize()
        .unwrap();
    assert!(home.join(".isolated-smoke").is_file());
    assert!(
        agent_core::data_dir()
            .canonicalize()
            .unwrap()
            .starts_with(&home)
    );
    let cwd = home.join("project").canonicalize().unwrap();
    assert!(cwd.starts_with(&home));
    let samples = cwd.join("src/search space");
    std::fs::create_dir(&samples).unwrap();
    std::fs::write(samples.join("a.txt"), "SAMPLE_KEY=Jade17\n").unwrap();
    std::fs::write(samples.join("b.txt"), "SAMPLE_KEY=Amber29\n").unwrap();
    for args in [vec!["init", "-q"], vec!["add", "src/search space/a.txt"]] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&cwd)
                .status()
                .unwrap()
                .success()
        );
    }
    let mode = PermissionMode::Bypass;
    let launch = Launch {
        cwd,
        resume: None,
        mode,
        extra_dirs: vec![],
        extensions: ExtensionSet {
            runtime_search: true,
            instructions: Some(format!(
                "{}\n\n{}",
                include_str!("../../peregrine/src/extensions/prompts/base.md"),
                include_str!("../../peregrine/src/extensions/prompts/pi.md")
            )),
            ..Default::default()
        },
    };
    let spawn = PI.command(&PI.locate().unwrap(), &launch);
    let mut runner = StageRunner::new(
        PI.create_driver(DriverOptions {
            title: None,
            resume: None,
            mode,
        }),
        Some(home.join("logs")),
    );
    let output = runner.start(&spawn).unwrap();
    let mut requests = 0;
    let mut session = None;
    for (prompt, expected) in [
        (
            "请在 src/search space 的全部 txt 文件（含未跟踪）里查找 SAMPLE_KEY，按文件名排序。只回复两个值，用 / 分隔。",
            "Jade17/Amber29",
        ),
        (
            "不要再用工具。把上一条回答的两个值倒过来，仍然只回复两个值，用 / 分隔。",
            "Amber29/Jade17",
        ),
    ] {
        let start = runner.driver().items().len();
        runner
            .send(&UserMessage {
                text: prompt.into(),
                images: vec![],
                references: vec![],
                follow_up: false,
            })
            .unwrap();
        let until = Instant::now() + Duration::from_secs(75);
        while runner.driver().activity() != Activity::Idle || runner.driver().items().len() == start
        {
            assert!(Instant::now() < until && !output.is_closed());
            if let Ok(next) = output.try_recv() {
                if matches!(&next, agent_core::Output::Frame { frame, .. } if frame["title"] == "peregrine-runtime:v1")
                {
                    requests += 1;
                }
                runner.receive(next);
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let items = &runner.driver().items()[start..];
        assert!(items.iter().any(
            |item| matches!(&item.kind, ItemKind::Assistant { text, .. } if text.contains(expected))
        ));
        let current = runner.driver().state().session_ref.clone().unwrap();
        if let Some(id) = session.replace(current.clone()) {
            assert_eq!(id, current);
        } else {
            let mut calls = 0;
            let mut attempts = 0;
            for item in items {
                if let ItemKind::Tool(tool) = &item.kind {
                    eprintln!("search call {}", tool.input);
                    if tool.input["command"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("rg "))
                    {
                        attempts += 1;
                    }
                    calls += 1;
                }
            }
            assert!(calls > 0 && attempts <= 1);
        }
        eprintln!("passed {expected}");
    }
    assert!(requests > 0);
    let log = std::fs::read_to_string(runner.log_path().unwrap()).unwrap();
    assert!(!log.contains("peregrine-runtime:v1") && !log.contains("Peregrine 当前搜索环境"));
    runner.release().unwrap().shutdown(Duration::from_secs(2));
}
