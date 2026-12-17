//! Codex's native app-server transport. The driver is independent of the
//! process and can rebuild a conversation from its recorded JSON-RPC frames.
mod adapter;
mod driver;

pub use adapter::{is_managed, managed_home, show_in_codex, CODEX, CodexAdapter, fork_before, fork_before_with_history};
