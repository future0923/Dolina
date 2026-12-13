//! In-memory host with scripted workers, human decisions and a logical clock.
//! cargo run --offline --locked -p agent_orchestration --example flow_review -- [--pass|--reject|--limit]
use agent_orchestration::*;
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Fix,
    Pass,
    Reject,
    Limit,
}

// These grants belong only to the in-process script. No external adapter is used.
fn context(mode: Mode) -> Context {
    let patch = if mode == Mode::Pass {
        "重试复用原幂等键"
    } else {
        "重试重新生成幂等键"
    };
    let mut ctx = Context {
        inputs: Inputs::from([
            ("requirements".into(), "同一笔退款重试必须复用幂等键".into()),
            ("patch".into(), patch.into()),
            ("tests".into(), "仅覆盖首次成功，缺少重试用例".into()),
        ]),
        ..Context::default()
    };
    for (agent, engine, keys) in [
        (
            "req-reviewer",
            Engine::Pi,
            &["requirements", "patch", "issue", "gaps", "note", "feedback"][..],
        ),
        (
            "test-reviewer",
            Engine::Codex,
            &["requirements", "tests"][..],
        ),
    ] {
        let grant = Grant {
            agent: agent.into(),
            revision: 1,
            engine,
            model: "offline".into(),
            access: Access::InputOnly,
            inputs: keys.iter().copied().map(String::from).collect(),
            tools: Default::default(),
            scope: None,
        };
        let caps = Capabilities {
            engine,
            model: grant.model.clone(),
            boundary: Boundary::InputOnly,
            tools: Default::default(),
            extra_tools: Default::default(),
        };
        ctx.routes.insert(agent.into(), (grant, caps));
    }
    for (source, field, input) in [
        ("check-req", "finding", "issue"),
        ("check-tests", "coverage", "gaps"),
    ] {
        ctx.transfers.insert(Transfer {
            source: source.into(),
            field: field.into(),
            task: "fix-plan".into(),
            input: input.into(),
        });
    }
    ctx
}

fn scripted_worker(request: Request, mode: Mode) -> Completion {
    let data = request.inputs;
    let output = match request.task.as_str() {
        "check-req" => {
            json!({"needs-fix": mode != Mode::Pass, "finding": data["patch"]}).to_string()
        }
        "check-tests" => json!({"coverage": data["tests"]}).to_string(),
        "fix-plan" => {
            println!(
                "  issue={}，gaps={}，note={}",
                data["issue"], data["gaps"], data["note"]
            );
            if let Some(feedback) = data.get("feedback") {
                println!("  收到上轮反馈 feedback={feedback}");
            }
            let done = data.contains_key("feedback") && mode != Mode::Limit;
            let (plan, feedback) = if done {
                ("持久化幂等键，超时重试时复用，断言两次请求的键相同。", "")
            } else {
                ("持久化并复用幂等键。", "补充超时重试的断言")
            };
            json!({"plan": plan, "done": done, "feedback": feedback}).to_string()
        }
        "summary" => "验收项为重试前后幂等键相同。本步未读取报告或运行测试。".into(),
        "follow-up" => "待确认重复通知与并发重试是否使用同一幂等键。".into(),
        _ => return Completion::Failed("未知脚本任务".into()),
    };
    Completion::Success(output)
}

fn main() -> Result<()> {
    let mode = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => Mode::Fix,
        [arg] if arg == "--pass" => Mode::Pass,
        [arg] if arg == "--reject" => Mode::Reject,
        [arg] if arg == "--limit" => Mode::Limit,
        _ => {
            return Err(Error::Invalid(
                "usage: flow_review [--pass|--reject|--limit]",
            ));
        }
    };
    println!("离线演示，模型回复和每轮人工决定均由固定脚本模拟。");
    let mut db = Store::memory()?;
    let owner = Owner {
        project: "demo".into(),
        session: "offline".into(),
        stage: "review".into(),
        turn: "first".into(),
    };
    let flow = Flow::parse(include_str!("../../../docs/multi-agent/flow-review.json"))?;
    db.publish_flow(&owner.project, &flow)?;
    let mut ctx = context(mode);
    let run = db.start_flow(&owner, "review", &flow, &ctx, 0)?;
    let execute = |job: Dispatch| scripted_worker(job.request, mode);
    let count = db.run_batch(&owner, run, &ctx, || 1, execute)?;
    println!("首批并行审查 {count} 项，check-req 和 check-tests 已返回。");

    if matches!(mode, Mode::Fix | Mode::Limit) {
        db.append(&owner, run, "add-follow-up", &["follow-up"], &ctx, 2)?;
        println!("主会话追加已授权的 follow-up。");
    } else {
        db.seal(&owner, run, 2)?;
    }

    let notes = ["先给出修复思路", "补充重试断言", "再次核对验收条件"];
    for (index, note) in notes.into_iter().enumerate() {
        let snapshot = db.snapshot(&owner, run)?;
        if snapshot.outcome.is_some() {
            break;
        }
        let now = 3 + index as u64;
        if let Some(task) = snapshot.tasks.iter().find(|t| t.state == State::Awaiting) {
            let question = task.question.as_ref().ok_or(Error::State)?;
            println!("第 {} 轮审批　{}", index + 1, question.prompt);
            if mode == Mode::Reject {
                db.decide(&owner, run, question.id, Decision::Reject, now)?;
                println!("模拟人工拒绝。");
                break;
            }
            db.decide(&owner, run, question.id, Decision::Provide(note), now)?;
            ctx.answers.insert(question.id, note.into());
        }
        db.run_batch(&owner, run, &ctx, || now, execute)?;
        ctx.answers.clear();
    }

    let deliveries = db.inbox(&owner, run, 0)?;
    let [report] = deliveries.as_slice() else {
        return Err(Error::State);
    };
    println!("主会话收到汇合结果 {:?}", report.outcome);
    for entry in &report.entries {
        println!(
            "  {} {:?} {}",
            entry.task,
            entry.state,
            entry.output.as_deref().unwrap_or_default()
        );
    }
    Ok(())
}
