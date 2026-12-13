//! Offline comparison in disposable Git worktrees. No engine process or merge.
//! cargo run --offline --locked -p agent_orchestration --example compare_review -- [--choose-pi|--choose-codex]
use std::{fs, path::Path, process::Command};

use agent_orchestration::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

const FILE: &str = "policy.json";
const ORIGINAL: &str = r#"{"retries":0,"delay_ms":0}"#;
const MEMBERS: [(&str, Engine); 2] = [("pi", Engine::Pi), ("codex", Engine::Codex)];

// All directories are direct children of the private temporary root. Stop Git
// discovery there, clear inherited GIT_* overrides and disable user hooks.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let root = dir.parent().ok_or(Error::State)?;
    let output = Command::new("/usr/bin/git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("GIT_CEILING_DIRECTORIES", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=Demo",
            "-c",
            "user.email=demo@example.invalid",
        ])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn setup(baseline: &str) -> Result<(Bundle, Context)> {
    let mut ctx = Context::default();
    ctx.inputs.insert("baseline".into(), baseline.into());
    ctx.inputs.insert("current".into(), ORIGINAL.into());
    let mut agents = vec![];
    let mut tasks = vec![];
    for (id, engine) in MEMBERS {
        agents.push(json!({
            "id":id,"name":id,"revision":1,"description":"离线候选",
            "instructions":"仅根据输入给出 JSON 数据。","engine":engine,"model":"mock",
            "access":"input_only","tools":[],"memory":"off","delegation":"none"
        }));
        tasks.push(json!({
            "id":id,"agent":id,"input":["baseline","current"],"after":[],"timeoutSeconds":10,
            "instructions":"重试 1 至 3 次，每次至少间隔 100ms，总等待不超过 600ms。返回 retries 和 delay_ms。"
        }));
        let grant = Grant {
            agent: id.into(),
            revision: 1,
            engine,
            model: "mock".into(),
            access: Access::InputOnly,
            scope: None,
            tools: Default::default(),
            inputs: ["baseline".into(), "current".into()].into(),
        };
        let caps = Capabilities {
            engine,
            model: "mock".into(),
            boundary: Boundary::InputOnly,
            tools: Default::default(),
            extra_tools: Default::default(),
        };
        ctx.routes.insert(id.into(), (grant, caps));
    }
    let plan = Bundle::parse(&json!({
        "schemaVersion":"0.1","agents":agents,
        "team":{"id":"team","revision":1,"leader":"current","maxTasks":2,"maxParallel":2,"timeoutSeconds":60,
                "members":[{"agent":"pi","revision":1},{"agent":"codex","revision":1}]},
        "workflow":{"id":"compare","revision":1,"team":"team","teamRevision":1,
                    "inputs":["baseline","current"],"tasks":tasks,
                    "finish":{"after":["pi","codex"],"join":"all_success","target":"parent_inbox"}}
    }).to_string())?;
    Ok((plan, ctx))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    retries: u8,
    delay_ms: u16,
}

// Neither file paths nor Git arguments come from worker output.
fn verify(tree: &Path, baseline: &str, candidate: &Candidate) -> Result<()> {
    assert_eq!(git(tree, &["rev-parse", "HEAD"])?, baseline);
    assert_eq!(
        fs::read_to_string(tree.join(FILE))?,
        format!("{ORIGINAL}\n")
    );
    let p: Policy = serde_json::from_str(&candidate.output)?;
    let total = u32::from(p.retries) * u32::from(p.delay_ms);
    assert!((1..=3).contains(&p.retries) && p.delay_ms >= 100 && total <= 600);

    let proposal = serde_json::to_string(&p)?;
    fs::write(tree.join(FILE), format!("{proposal}\n"))?;
    assert_eq!(
        git(tree, &["diff", "--no-ext-diff", "--name-only", "HEAD"])?,
        FILE
    );
    let diff = git(tree, &["diff", "--no-ext-diff", "HEAD", "--", FILE])?;
    assert!(diff.ends_with(&format!("-{ORIGINAL}\n+{proposal}")));
    println!(
        "{:?}  {proposal}  总等待 {total} ms，断言通过",
        candidate.engine
    );
    Ok(())
}

fn main() -> Result<()> {
    let choice = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => None,
        [arg] if arg == "--choose-pi" => Some(Engine::Pi),
        [arg] if arg == "--choose-codex" => Some(Engine::Codex),
        _ => {
            return Err(Error::Invalid(
                "usage: compare_review [--choose-pi|--choose-codex]",
            ));
        }
    };
    let temp = tempfile::tempdir_in("/tmp")?;
    let root = temp.path().canonicalize()?;
    let repo = root.join("source");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "--quiet", "--template="])?;
    fs::write(repo.join(FILE), format!("{ORIGINAL}\n"))?;
    git(&repo, &["add", "--", FILE])?;
    git(&repo, &["commit", "--quiet", "-m", "synthetic baseline"])?;
    let baseline = git(&repo, &["rev-parse", "HEAD"])?;
    for (name, _) in MEMBERS {
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &format!("../{name}"),
                &baseline,
            ],
        )?;
    }

    let path = root.join("demo.sqlite");
    let mut db = Store::open(&path)?;
    let owner = Owner {
        project: "demo".into(),
        session: "offline".into(),
        stage: "review".into(),
        turn: "one".into(),
    };
    let (plan, mut ctx) = setup(&baseline)?;
    let run = db.start_comparison(&owner, "contest", &plan, &ctx, 0)?;
    db.run_batch(
        &owner,
        run,
        &ctx,
        || 1,
        |job| {
            let proposal = match job.request.engine {
                Engine::Claude => unreachable!("two-engine fixture"),
                Engine::Pi => json!({"retries":2,"delay_ms":250}),
                Engine::Codex => json!({"retries":3,"delay_ms":150}),
            };
            Completion::Success(proposal.to_string())
        },
    )?;
    let view = db.compare(&owner, run, &ctx)?;
    println!("离线模拟。宿主在两个临时工作树核对方案，共同基线 {ORIGINAL}");
    let mut selected = None;
    for (name, engine) in MEMBERS {
        let candidate = view
            .candidates
            .iter()
            .find(|c| c.engine == engine)
            .ok_or(Error::State)?;
        verify(&root.join(name), &baseline, candidate)?;
        if choice == Some(engine) {
            selected = Some(candidate.ticket);
        }
    }
    assert!(git(&repo, &["status", "--porcelain"])?.is_empty());
    ctx.inputs
        .insert("baseline".into(), git(&repo, &["rev-parse", "HEAD"])?);
    if let Some(engine) = choice {
        db.choose(&owner, &view, selected.ok_or(Error::State)?, &ctx)?;
        println!("按参数选定 {engine:?}。");
    } else {
        println!("仅展示对照，未选择。");
    }
    drop(db);
    let reopened = Store::open(path)?.compare(&owner, run, &ctx)?;
    assert_eq!(reopened.chosen, selected);
    temp.close()?;
    println!("数据库重开核对通过，未合并，临时目录已清理。");
    Ok(())
}
