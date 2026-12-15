//! Host-side orchestration. Model sessions and credentials stay with the host.
//! Optional Unix project tools use short-lived, local-only Git processes.
//! A host supplies fresh, independently enforced capabilities at dispatch. No
//! process I/O or callback runs inside a database transaction.
#![forbid(unsafe_code)]

mod attention;
#[cfg(unix)]
mod authority;
mod batch;
mod budget;
#[cfg(unix)]
mod candidate_space;
mod catalog;
#[cfg(unix)]
mod checkout;
mod comparison;
mod control;
mod definition;
mod fairness;
mod flow;
mod group_stop;
mod handoff;
mod host_queue;
mod host_runs;
#[cfg(target_os = "macos")]
pub mod isolated_edit;
#[cfg(target_os = "macos")]
mod local_signer;
mod managed;
mod parent_report;
#[cfg(all(feature = "driver-session", target_os = "macos"))]
mod pi_checkpoint;
mod policy;
mod pools;
mod progress;
#[cfg(unix)]
mod project;
#[cfg(unix)]
mod project_source;
#[cfg(target_os = "macos")]
mod sandbox_checks;
mod scheduler;
mod session_capacity;
mod store;
mod stream;

pub use attention::*;
#[cfg(unix)]
pub use authority::ApprovalAudit;
pub use budget::{AttemptCharge, ChargeState, ExecutionBudget};
#[cfg(unix)]
pub use candidate_space::*;
pub use comparison::*;
pub use control::{Decision, Question, Transfer};
pub use definition::*;
pub use fairness::{QUEUE_LEASE_MS, QueueEntry, QueueState};
pub use flow::*;
pub use group_stop::*;
pub use handoff::*;
pub use host_runs::{HOST_RUN_MAX, HostReport, HostReportMove, HostReportState, HostRun};
#[cfg(target_os = "macos")]
pub use local_signer::LocalSigner;
pub use managed::{ManagedWorker, WorkerEvent};
pub use parent_report::*;
pub use policy::*;
pub use pools::ResourcePools;
pub use progress::*;
#[cfg(unix)]
pub use project::*;
#[cfg(target_os = "macos")]
pub use sandbox_checks::PythonCheck;
pub use scheduler::*;
pub use session_capacity::*;
pub use store::Store;
pub use stream::{Completion, Stream, StreamError};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Definition(#[from] DefinitionError),
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error("storage operation failed")]
    Storage(#[from] rusqlite::Error),
    #[error("invalid stored data")]
    Encoding(#[from] serde_json::Error),
    #[error("unable to open private store")]
    Io(#[from] std::io::Error),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("not found in this scope")]
    NotFound,
    #[error("identity already used for different content")]
    Conflict,
    #[error("attempt is no longer current")]
    Stale,
    #[error("missing or changed authorization, route or input")]
    Unauthorized,
    #[error("execution budget unavailable or unsupported")]
    Budget,
    #[error("not enough execution slots for this delegation")]
    Capacity,
    #[error("transition is not allowed in the current state")]
    State,
}
