//! Run against the installed CLI and configured provider. Set CODEX_HOME to
//! an isolated copy of the configuration before running. No GPUI involved.
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use agent_codex::CODEX;
use agent_core::{
    AgentAdapter, Answer, ApprovalChoice, ConversationMeta, ConversationStore, DriverOptions,
    ItemKind, Launch, NativeResume, Output, StageLog, StageRunner, UserMessage,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let cwd =
        PathBuf::from(args.next().ok_or("pass an isolated working directory")?).canonicalize()?;
    let app_data = PathBuf::from(
        args.next()
            .ok_or("pass an isolated Peregrine data directory")?,
    );
    let action = args
        .next()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| "resume".into());
    let scratch = tempfile::tempdir()?;
    let program = CODEX.locate().ok_or("Codex not installed")?;
    let catalog = CODEX.catalog(&program)?;
    println!(
        "detected {program:?}; models: {}; signed in: {:?}",
        catalog.models.len(),
        CODEX.signed_in(&program)?
    );

    let index = ConversationStore::new(&app_data);
    let mode = if action == "resume" || action == "stop" {
        agent_core::PermissionMode::ReadOnly
    } else {
        agent_core::PermissionMode::AcceptEdits
    };
    let options = DriverOptions {
        title: None,
        resume: None,
        mode,
    };
    let mut record = ConversationMeta::new(
        "Codex protocol smoke".into(),
        cwd.clone(),
        cwd.clone(),
        "codex".into(),
        agent_core::now_ms(),
    );
    let stages_dir = index.stages(record.id);
    let mut launch = Launch {
        cwd,
        extra_dirs: Vec::new(),
        mode,
        resume: None,
        extensions: Default::default(),
    };
    let mut runner = StageRunner::new(
        CODEX.create_driver(options.clone()),
        Some(scratch.path().into()),
    );
    let output = runner.start_with_launch(&CODEX.command(&program, &launch), &launch)?;
    drive(&mut runner, &output, |r| Ok(r.driver().ready()))?;
    let choice = match action.as_str() {
        "approve" => Some(ApprovalChoice::Allow),
        "deny" => Some(ApprovalChoice::Deny),
        "resume" | "stop" => None,
        _ => return Err("expected resume, stop, approve or deny".into()),
    };
    let prompt = if choice.is_some() || action == "stop" {
        "Peregrine protocol test"
    } else {
        "Remember codeword PEREGRINE_CINNABAR_37. Reply with only the codeword. Do not call tools."
    };
    index.create(&record)?;
    runner.send_recorded(
        &UserMessage {
            text: prompt.into(),
            follow_up: false,
            references: vec![], images: Vec::new(),
        },
        stages_dir.clone(),
    )?;
    let mut streamed = false;
    let mut approved = false;
    let mut stopped = false;
    drive(&mut runner, &output, |r| {
        streamed |= r.driver().items().iter().any(|i| matches!(&i.kind, ItemKind::Assistant { streaming: true, text } if !text.is_empty()));
        if let Some(choice) = choice
            && let Some(request) = r.driver().items().iter().find_map(|i| match &i.kind {
                ItemKind::Tool(t) => t.approval_request.clone(),
                _ => None,
            })
        {
            assert!(!approved, "unexpected second approval");
            r.respond(
                &request,
                Answer::Approval {
                    choice,
                    edited: None,
                    reason: String::new(),
                },
            )?;
            approved = true;
        }
        if action == "stop" && streamed && !stopped {
            r.interrupt();
            stopped = true;
        }
        Ok(!r.driver().state().running)
    })?;
    let answer = answers(&runner);
    if let Some(choice) = choice {
        assert!(approved, "Codex did not ask for approval");
        let outcome = runner.driver().items().iter().find_map(|i| match &i.kind {
            ItemKind::Tool(t) => t.approval.as_ref(),
            _ => None,
        });
        assert!(
            match choice {
                ApprovalChoice::Allow =>
                    matches!(outcome, Some(agent_core::ApprovalOutcome::Allowed { .. })),
                ApprovalChoice::Deny =>
                    matches!(outcome, Some(agent_core::ApprovalOutcome::Denied { .. })),
                _ => false,
            },
            "approval not settled: {outcome:?}"
        );
    } else {
        assert!(streamed, "no streamed delta was observed");
        if action == "stop" {
            assert!(stopped);
        } else {
            assert!(
                answer.contains("PEREGRINE_CINNABAR_37"),
                "missing first codeword: {answer:?}"
            );
        }
    }
    let state = runner.driver().state();
    let id = state
        .provider_session_id
        .clone()
        .ok_or("no native thread ID")?;
    let path = state.session_ref.as_ref().map(PathBuf::from);
    let reference = NativeResume::Provider {
        id: id.clone(),
        path,
    };
    record.resume = Some(reference.clone());
    index.update(&record)?;
    if let Some(process) = runner.release() {
        process.shutdown(Duration::from_secs(2));
    }

    // Read the saved index/rollout, replay the persistent local stage, and
    // start a fresh process. No prompt is sent if the target doesn't match.
    let saved = index.load(record.id)?;
    assert_eq!(saved.resume.as_ref(), Some(&reference));
    let native = CODEX.load_history(&reference)?;
    assert_eq!(native["id"], id);
    let stages = StageLog::read_stages(&stages_dir);
    let options = DriverOptions {
        title: Some(record.title),
        resume: Some(id.clone()),
        mode,
    };
    let mut reopened = StageRunner::new(CODEX.create_driver(options), Some(scratch.path().into()));
    reopened.driver_mut().restore(Some(native), &stages);
    assert_eq!(answers(&reopened), answer);
    assert_eq!(
        reopened
            .driver()
            .items()
            .iter()
            .filter(|i| matches!(i.kind, ItemKind::User { .. }))
            .count(),
        1
    );
    launch.resume = Some(CODEX.resume_argument(&reference)?);
    let output = reopened.start_with_launch(&CODEX.command(&program, &launch), &launch)?;
    drive(&mut reopened, &output, |r| Ok(r.driver().ready()))?;
    assert_eq!(
        reopened.driver().state().provider_session_id.as_deref(),
        Some(id.as_str())
    );
    if action == "resume" {
        reopened.send_recorded(
            &UserMessage {
                text:
                    "Reply with only the exact codeword from my first message. Do not call tools."
                        .into(),
                follow_up: false,
                references: vec![], images: Vec::new(),
            },
            stages_dir,
        )?;
        drive(&mut reopened, &output, |r| Ok(!r.driver().state().running))?;
        let answer = answers(&reopened);
        assert_eq!(
            answer.matches("PEREGRINE_CINNABAR_37").count(),
            2,
            "native resume did not recall the codeword: {answer:?}"
        );
    }
    if let Some(process) = reopened.release() {
        process.shutdown(Duration::from_secs(2));
    }
    println!("{action}: passed; stable thread ID {id}");
    Ok(())
}

fn answers(runner: &StageRunner) -> String {
    runner
        .driver()
        .items()
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Assistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn drive(
    runner: &mut StageRunner,
    output: &async_channel::Receiver<Output>,
    mut done: impl FnMut(&mut StageRunner) -> Result<bool, Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let until = Instant::now() + Duration::from_secs(75);
    while Instant::now() < until {
        if let Some(error) = runner.driver().startup_error() {
            return Err(error.to_owned().into());
        }
        if done(runner)? {
            return Ok(());
        }
        match output.try_recv() {
            Ok(Output::Exit(code)) => return Err(format!("app-server exited: {code:?}").into()),
            Ok(output) => runner.receive(output),
            Err(async_channel::TryRecvError::Closed) => {
                return Err("app-server disconnected".into());
            }
            Err(async_channel::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    Err("app-server timed out".into())
}
