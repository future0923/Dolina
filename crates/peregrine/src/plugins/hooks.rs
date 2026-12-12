//! Extension point `hooks`: plugins see a prompt before it is sent and a
//! conversation when a turn ends or it is archived. Hooks get plain data,
//! never the UI. Each one has two seconds; a hook that times out, fails or
//! panics lets the prompt through unless it registered `OnError::Deny`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::extensions::{Overrides, Result};

pub(crate) const LIMIT: Duration = Duration::from_secs(2);
/// Separates a prompt from the notes hooks leave for the agent. The
/// transcript shows only what comes before it.
const NOTE_MARKER: &str = "\n\nPeregrine note (from the app, not typed by the user):\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnError {
    Pass,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moment {
    /// `turn.end`: the agent finished answering.
    TurnEnd,
    /// `session.archive`: the user archived the conversation.
    Archive,
}

/// The conversation a hook runs for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Conversation {
    pub root: PathBuf,
    pub project: PathBuf,
    /// The agent it runs, by id.
    pub agent: String,
    pub id: Option<String>,
    pub group: bool,
    pub linked: bool,
    pub automation: bool,
    pub overrides: Overrides,
}

/// `prompt.before`: what the user is about to send.
#[derive(Clone, Debug)]
pub(crate) struct Prompt {
    pub conversation: Conversation,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Pass,
    /// Send as is and tell the user something.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the built-in plugins tell the agent too, with Done"
        )
    )]
    Notify(String),
    /// The hook already did what the prompt asks: tell the user `notice`
    /// and the agent `note`, so it doesn't do the same thing again. The note
    /// is sent with the prompt but not shown in the transcript.
    Done {
        notice: String,
        note: String,
    },
    /// Send this text instead; later hooks see it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "no built-in plugin rewrites prompts yet")
    )]
    Rewrite(String),
    /// Don't send; the draft stays and the user sees why.
    Deny(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub text: String,
    pub notices: Vec<String>,
    /// For the agent only; see [`attach_notes`].
    pub notes: Vec<String>,
    pub denied: Option<String>,
}

/// The prompt the agent gets: `text` followed by the hooks' notes.
pub(crate) fn attach_notes(mut text: String, notes: &[String]) -> String {
    if !notes.is_empty() {
        text.push_str(NOTE_MARKER);
        text.push_str(&notes.join("\n"));
    }
    text
}

/// What the user typed, without the notes hooks added for the agent.
pub(crate) fn strip_notes(text: &str) -> &str {
    text.rsplit_once(NOTE_MARKER)
        .map_or(text, |(typed, _)| typed)
}

/// `turn.end` and `session.archive`: the user's messages, oldest first,
/// without attached context.
#[derive(Clone, Debug)]
pub(crate) struct Turn {
    pub conversation: Conversation,
    pub moment: Moment,
    pub user: Vec<String>,
}

/// Work a turn hook leaves for later. The conversation cancels it when the
/// user sends another prompt before `delay` is over; after archiving it
/// always runs.
pub(crate) struct Job {
    pub plugin: &'static str,
    pub delay: Duration,
    run: Box<dyn FnOnce() + Send>,
}

impl Job {
    pub(crate) fn new(delay: Duration, run: impl FnOnce() + Send + 'static) -> Self {
        Self {
            plugin: "",
            delay,
            run: Box::new(run),
        }
    }

    /// Runs on a background thread; a panic is logged, not propagated.
    pub(crate) fn run(self) {
        let plugin = self.plugin;
        if catch_unwind(AssertUnwindSafe(self.run)).is_err() {
            log::warn!("plugin {plugin}: a hook job panicked");
        }
    }
}

pub(crate) type PromptHook = dyn Fn(&Prompt) -> Result<Decision> + Send + Sync;
pub(crate) type TurnHook = dyn Fn(&Turn) -> Result<Option<Job>> + Send + Sync;

/// Runs `hook` on its own thread so a slow one can be abandoned after `limit`.
fn call<E, T>(
    hook: Arc<dyn Fn(&E) -> Result<T> + Send + Sync>,
    event: E,
    limit: Duration,
) -> Result<T>
where
    E: Send + 'static,
    T: Send + 'static,
{
    let (done, result) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("plugin hook".into())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| hook(&event)))
                .unwrap_or_else(|_| Err("钩子崩溃".into()));
            let _ = done.send(outcome);
        })
        .map_err(|error| format!("无法启动钩子：{error}"))?;
    result
        .recv_timeout(limit)
        .map_err(|_| format!("钩子超过 {} 秒没有返回", limit.as_secs_f32()))?
}

pub(super) fn before_prompt(
    hooks: Vec<(&'static str, &'static str, OnError, Arc<PromptHook>)>,
    mut prompt: Prompt,
    limit: Duration,
) -> Outcome {
    let mut notices = vec![];
    let mut notes = vec![];
    for (id, name, on_error, hook) in hooks {
        let decision = match call(hook, prompt.clone(), limit) {
            Ok(decision) => decision,
            Err(error) if on_error == OnError::Deny => {
                Decision::Deny(format!("「{name}」插件没能检查这条消息：{error}"))
            }
            Err(error) => {
                log::warn!("plugin {id}: prompt.before let the prompt through: {error}");
                Decision::Pass
            }
        };
        match decision {
            Decision::Pass => {}
            Decision::Notify(notice) => notices.push(notice),
            Decision::Done { notice, note } => {
                notices.push(notice);
                notes.push(note);
            }
            Decision::Rewrite(text) => prompt.text = text,
            Decision::Deny(reason) => {
                return Outcome {
                    text: prompt.text,
                    notices,
                    notes: vec![],
                    denied: Some(reason),
                };
            }
        }
    }
    Outcome {
        text: prompt.text,
        notices,
        notes,
        denied: None,
    }
}

pub(super) fn after_turn(
    hooks: Vec<(&'static str, Arc<TurnHook>)>,
    turn: Turn,
    limit: Duration,
) -> Vec<Job> {
    hooks
        .into_iter()
        .filter_map(|(id, hook)| match call(hook, turn.clone(), limit) {
            Ok(job) => job.map(|job| Job { plugin: id, ..job }),
            Err(error) => {
                log::warn!("plugin {id}: turn hook skipped: {error}");
                None
            }
        })
        .collect()
}
