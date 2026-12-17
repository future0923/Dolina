//! pi in RPC mode (`pi --mode rpc`: JSONL commands on stdin, responses and
//! session events on stdout): the wire types, the chat driver, and the adapter.

mod adapter;
mod driver;
mod history;
mod protocol;

pub use adapter::{DESCRIPTOR, PI, PiAdapter};
pub use driver::PiDriver;
pub use history::{fork_before, fork_conversation, fork_member};
pub use protocol::*;
