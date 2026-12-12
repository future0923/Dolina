//! Drive a real pi end to end through `StageRunner`, then rebuild the chat
//! from the stage log and check that it matches what the live stage showed.
//!
//!   cargo run -p agent_pi --example smoke -- <cwd> "<prompt>"
//!
//! pi is found the way the app finds it. Approval requests are answered with `allow`.

use std::path::PathBuf;
use std::time::Duration;

use agent_core::{
    Activity, AgentAdapter as _, Answer, ApprovalChoice, ChatDriver as _, DriverOptions, ItemKind, Launch, Output, StageLog,
    StageRunner, UserMessage, replay,
};
use agent_pi::{DESCRIPTOR, PI, PiDriver};

fn main() {
    let mut args = std::env::args().skip(1);
    let cwd = PathBuf::from(args.next().expect("cwd"));
    let prompt = args.next().expect("prompt");
    let program = PI.locate().expect("pi not found: set PEREGRINE_PI_BIN or put pi on PATH");

    let options = DriverOptions { title: None, resume: None, mode: DESCRIPTOR.default_mode };
    let mut runner = StageRunner::new(PI.create_driver(options.clone()), Some(std::env::temp_dir().join("peregrine-smoke")));
    let launch = Launch { cwd, resume: None, mode: options.mode, extra_dirs: Vec::new(), extensions: Default::default() };
    let output = runner.start(&PI.command(&program, &launch)).expect("start pi");
    runner.send(&UserMessage { text: prompt, follow_up: false, references: vec![], images: Vec::new() }).expect("send");

    while let Ok(next) = output.recv_blocking() {
        let exited = matches!(next, Output::Exit(_));
        runner.receive(next);
        let waiting: Vec<String> = runner
            .driver()
            .items()
            .iter()
            .filter_map(|item| match &item.kind {
                ItemKind::Tool(tool) => tool.approval_request.clone(),
                _ => None,
            })
            .collect();
        for request in waiting {
            println!("approving {request}");
            let answer = Answer::Approval { choice: ApprovalChoice::Allow, edited: None, reason: String::new() };
            runner.respond(&request, answer).expect("approve");
        }
        let driver = runner.driver();
        if exited || (driver.activity() == Activity::Idle && driver.state().last_turn.is_some()) {
            break;
        }
    }
    if let Some(process) = runner.release() {
        process.shutdown(Duration::from_secs(2));
    }

    for item in runner.driver().items() {
        println!("#{} {:?}", item.id, item.kind);
    }
    let state = runner.driver().state();
    println!("model: {:?}", state.model.as_ref().map(|model| &model.id));
    println!("title: {:?}  session: {:?}", state.title, state.session_ref);
    println!("last turn: {:?}", state.last_turn);

    let path = runner.log_path().expect("log path").to_path_buf();
    let records = StageLog::read(&path).expect("read log");
    let mut rebuilt = PiDriver::new(options);
    replay(&mut rebuilt, &records);
    let kinds = |driver: &dyn agent_core::ChatDriver| driver.items().iter().map(|item| (item.id, item.kind.clone())).collect::<Vec<_>>();
    assert_eq!(kinds(&rebuilt), kinds(runner.driver()), "replay differs from the live stage");
    assert_eq!(rebuilt.state(), runner.driver().state(), "replay state differs from the live stage");
    println!("replay matches live items and state: {} items from {} records in {}", rebuilt.items().len(), records.len(), path.display());
}
