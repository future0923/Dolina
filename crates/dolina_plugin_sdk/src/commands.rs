//! Statically linked services for interactive calls and scheduled jobs.
//!
//! Registrations contain metadata and function pointers only. The host matches
//! the approved package and checks permissions before calling the handler.
//! Native code runs in the host process. These types do not sandbox it.

use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// One service in a linked plugin. A matching plugin name alone cannot
/// authorize a package with different contents.
#[derive(Clone, Copy)]
pub struct Registration {
    pub plugin: &'static str,
    pub server: &'static str,
    /// Change when the linked implementation becomes incompatible.
    pub revision: &'static str,
    /// Exact approved package fingerprints supported by this implementation.
    pub fingerprints: &'static [&'static str],
    pub commands: &'static [Command],
}

#[derive(Clone, Copy)]
pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON schema for the command's input, stored as static source text.
    pub input: &'static str,
    pub category: Category,
    pub handler: Handler,
}

#[derive(Clone, Copy)]
pub enum Handler {
    Call(fn(&Context, Value) -> Result<Value, String>),
    /// Both interactive calls and scheduled starts use the same provider.
    Job(&'static dyn JobProvider),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Read,
    Device,
    Execute,
    Destructive,
    External,
}

impl Category {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Device => "device",
            Self::Execute => "execute",
            Self::Destructive => "destructive",
            Self::External => "external",
        }
    }
}

/// Host-supplied provenance. Never derive the caller from command arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Agent,
    Button,
    Host,
    Plan { id: u64, title: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    pub root: PathBuf,
    /// The project's authorized directories, including any extra repositories.
    pub dirs: Vec<PathBuf>,
}

/// Context for a single invocation. Trusted in-process code must itself keep
/// access within the approved project, service storage and external targets.
#[derive(Clone, Debug)]
pub struct Context {
    pub origin: Origin,
    /// Stable across recovery of the same scheduled dispatch.
    pub request_id: String,
    pub project: Option<Project>,
    pub conversation: Option<String>,
    /// Host-selected private directory for this plugin, project and service.
    /// Create it on demand. Discovery and read-only calls need not create it.
    pub storage: PathBuf,
    /// Approved external environment digest, when present. Verify the current
    /// target still matches the approval before sending the request.
    pub environment_digest: Option<String>,
    pub deadline: Instant,
    pub cancelled: Arc<AtomicBool>,
}

impl Context {
    /// Check before side effects and between bounded units of work. Cancellation
    /// of a call does not imply cancellation of an already accepted durable job.
    pub fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("插件调用已取消".into());
        }
        if Instant::now() >= self.deadline {
            return Err("插件调用已超时".into());
        }
        Ok(())
    }
}

/// Implementations can receive calls concurrently for different projects.
/// Bind each durable request to its project, plan and request ID. Never
/// accept a handle belonging to a different request or start from lookup.
pub trait JobProvider: Send + Sync {
    /// Describe supported presets without starting a job.
    fn describe(&self, ctx: &Context) -> Result<Offer, String>;
    /// Start once for this request. Recheck the scope and preset on plan starts.
    fn start(&self, ctx: &Context, request: Start) -> Result<Receipt, String>;
    /// Plan recovery only. Return Missing only when definitely never accepted.
    fn lookup(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String>;
    fn status(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String>;
    fn cancel(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String>;
    /// Return the same terminal state and handle as the final status.
    fn result(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// Opaque identifier for the configuration the user reviewed.
    pub scope: String,
    pub presets: Vec<Preset>,
}

impl Offer {
    pub fn new(scope: impl Into<String>, presets: Vec<Preset>) -> Self {
        Self {
            scope: scope.into(),
            presets,
        }
    }

    pub fn into_value(self) -> Value {
        let mut value = Value::Object(Default::default());
        value["scope"] = self.scope.into();
        value["presets"] = self.presets.into_iter().map(Preset::into_value).collect();
        value
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    pub title: String,
    pub input: Value,
}

impl Preset {
    pub fn new(title: impl Into<String>, input: Value) -> Self {
        Self {
            title: title.into(),
            input,
        }
    }

    pub fn into_value(self) -> Value {
        let mut value = Value::Object(Default::default());
        value["title"] = self.title.into();
        value["input"] = self.input;
        value
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub input: Value,
    /// The reviewed offer's scope for a plan. Interactive calls have no scope.
    pub scope: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    /// May be absent while looking up a request after a restart.
    pub handle: Option<String>,
    pub cursor: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Building,
    Running,
    Cancelling,
    Passed,
    Failed,
    Cancelled,
    Interrupted,
    Error,
    /// Only for a lookup that confirms the request was never accepted.
    Missing,
}

impl State {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Building => "building",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Error => "error",
            Self::Missing => "missing",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
}

impl Counts {
    pub fn into_value(self) -> Value {
        serde_json::json!({"passed":self.passed,"failed":self.failed,"skipped":self.skipped})
    }
}

/// The host validates handle identity, cursor monotonicity and terminal state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub state: State,
    pub handle: Option<String>,
    /// Zero without progress means this reply does not advance the cursor.
    pub cursor: u64,
    pub summary: Option<String>,
    /// A report reference for this handle, never a local file path.
    pub report: Option<String>,
    pub progress: Option<Value>,
    pub counts: Vec<Counts>,
}

impl Receipt {
    pub fn new(state: State, handle: impl Into<String>) -> Self {
        Self {
            state,
            handle: (state != State::Missing).then(|| handle.into()),
            ..Self::missing()
        }
    }

    pub fn missing() -> Self {
        Self {
            state: State::Missing,
            handle: None,
            cursor: 0,
            summary: None,
            report: None,
            progress: None,
            counts: Vec::new(),
        }
    }

    /// Use the same sparse wire format as jobs.*. In particular, a cancellation
    /// acknowledgement without an update must not reset the persisted cursor.
    pub fn into_value(self) -> Value {
        let mut value = Value::Object(Default::default());
        value["state"] = self.state.as_str().into();
        if let Some(handle) = self.handle {
            value["handle"] = handle.into();
        }
        if self.cursor != 0 || self.progress.is_some() {
            value["cursor"] = self.cursor.into();
        }
        if let Some(summary) = self.summary {
            value["summary"] = summary.into();
        }
        if let Some(report) = self.report {
            value["report"] = report.into();
        }
        if let Some(progress) = self.progress {
            value["progress"] = progress;
        }
        if !self.counts.is_empty() {
            value["counts"] = self.counts.into_iter().map(Counts::into_value).collect();
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn linked_calls_share_cancellation_and_observe_deadlines() {
        let mut ctx = Context {
            origin: Origin::Button,
            request_id: "r1".into(),
            project: None,
            conversation: None,
            storage: "unused".into(),
            environment_digest: None,
            deadline: Instant::now() + Duration::from_secs(60),
            cancelled: Arc::default(),
        };
        let command = Handler::Call(|ctx, args| {
            ctx.check()?;
            Ok(args)
        });
        let Handler::Call(call) = command else {
            unreachable!()
        };
        assert_eq!(call(&ctx, json!(1)).unwrap(), 1);
        let running = ctx.clone();
        ctx.cancelled.store(true, Ordering::Release);
        assert!(call(&running, json!(2)).is_err());
        ctx.cancelled = Arc::default();
        ctx.deadline = Instant::now();
        assert!(call(&ctx, json!(3)).is_err());
    }

    #[test]
    fn jobs_use_the_existing_offer_and_receipt_format() {
        let input = json!({"targets":["a","b"]});
        let offer = Offer::new("scope-1", vec![Preset::new("daily", input.clone())]);
        assert_eq!(
            offer.into_value(),
            json!({
                "scope":"scope-1","presets":[{"title":"daily","input":input}]
            })
        );
        assert_eq!(Receipt::missing().into_value(), json!({"state":"missing"}));
        let cancel = Receipt::new(State::Cancelling, "task");
        assert_eq!(
            cancel.into_value(),
            json!({"state":"cancelling","handle":"task"})
        );
        let mut status = Receipt::new(State::Running, "task");
        status.progress = Some(json!({"current":2}));
        assert_eq!(
            status.into_value(),
            json!({
                "state":"running","handle":"task","cursor":0,"progress":{"current":2}
            })
        );
        let result = Receipt {
            cursor: 9,
            summary: Some("done".into()),
            report: Some("task".into()),
            counts: vec![Counts {
                passed: 2,
                ..Default::default()
            }],
            ..Receipt::new(State::Passed, "task")
        };
        assert_eq!(
            result.into_value(),
            json!({
                "state":"passed","handle":"task","cursor":9,"report":"task","summary":"done",
                "counts":[{"passed":2,"failed":0,"skipped":0}]
            })
        );
    }
}
