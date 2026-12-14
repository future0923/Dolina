//! What every agent shares: the chat model the window renders, the traits
//! each agent implements, and the runner that owns an agent process and its
//! stage log.
//!
//! Nothing here depends on GPUI or on a particular agent.

mod agent;
mod bundled_rg;
mod driver;
mod environment;
mod model;
mod process;
pub mod runtime;
pub use process::spawn_with_child_signal_delivery;
mod stage;
mod state;
mod store;
pub mod text;

pub use agent::*;
pub use driver::*;
pub use environment::*;
pub use model::*;
pub use process::*;
pub use stage::*;
pub use state::*;
pub use store::*;

pub const PREFERENCE_HEADER: &str = "Peregrine 用户偏好（仅作默认设置，当前请求优先）\n";

/// Shared application data root for the window and Agent adapters.
pub fn data_dir() -> std::path::PathBuf {
    std::env::var_os("PEREGRINE_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("Peregrine"))
}

/// Wall-clock time in Unix milliseconds, the clock every record is stamped with.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}
