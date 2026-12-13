use agent_orchestration::*;

pub fn setup() -> (Owner, Flow, Context) {
    let (owner, _, mut ctx) = crate::common::setup();
    let flow = Flow::parse(include_str!(
        "../../../../docs/multi-agent/flow-review.json"
    ))
    .unwrap();
    let inputs = &mut ctx.routes.get_mut("req-reviewer").unwrap().0.inputs;
    inputs.extend(["issue", "gaps", "note", "feedback"].map(String::from));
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
    (owner, flow, ctx)
}
