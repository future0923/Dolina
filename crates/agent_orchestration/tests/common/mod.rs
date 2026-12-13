use agent_orchestration::*;

// The report is synthetic. Only the test fixture can infer a trusted route
// from a role; the production host must measure/enforce it independently.
pub fn setup() -> (Owner, Bundle, Context) {
    let plan = Bundle::parse(include_str!(
        "../../../../docs/multi-agent/generated-review.json"
    ))
    .unwrap();
    let owner = Owner {
        project: "project-1".into(),
        session: "s1".into(),
        stage: "stage-1".into(),
        turn: "parent-1".into(),
    };
    let mut ctx = Context {
        inputs: Inputs::from([
            ("requirements".into(), "COMMON_32".into()),
            ("patch".into(), "ONLY_PATCH_37".into()),
            ("tests".into(), "ONLY_TESTS_82".into()),
            ("other".into(), "NEVER_SENT_10".into()),
        ]),
        ..Context::default()
    };
    for task in &plan.workflow.tasks {
        let role = plan.agents.iter().find(|a| a.id == task.agent).unwrap();
        let engine = role.engine;
        let model = String::from(match engine {
            Engine::Pi => "loopback",
            Engine::Codex => "gpt-5.4",
            Engine::Claude => "claude-loopback",
        });
        let grant = Grant {
            agent: role.id.clone(),
            revision: role.revision,
            engine,
            model: model.clone(),
            access: Access::InputOnly,
            tools: Default::default(),
            inputs: task.input.iter().cloned().collect(),
            scope: None,
        };
        let report = Capabilities {
            engine,
            model,
            boundary: Boundary::InputOnly,
            tools: Default::default(),
            extra_tools: Default::default(),
        };
        ctx.routes.insert(role.id.clone(), (grant, report));
    }
    (owner, plan, ctx)
}
