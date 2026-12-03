//! Client for pi's RPC mode (`pi --mode rpc`): JSONL commands on stdin,
//! responses and session events on stdout.

mod client;
mod protocol;

pub use client::{PiClient, PiConfig, PiError};
pub use protocol::*;
