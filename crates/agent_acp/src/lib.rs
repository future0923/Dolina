//! Agents that speak the Agent Client Protocol (ACP). One driver serves them
//! all; each agent adds a dialect for what it names its own way, and an adapter
//! that finds, checks and starts it.

mod dialect;
mod driver;
mod opencode;
mod probe;

pub use dialect::AcpDialect;
pub use driver::AcpDriver;
pub use opencode::{OPENCODE, OPENCODE_DIALECT, OpenCodeAdapter, OpenCodeStream, completed_command, opencode_config, MIN_MAJOR, version_too_old};
