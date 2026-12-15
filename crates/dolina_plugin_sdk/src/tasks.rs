//! Trusted, statically linked adapters for approved task sources.
//! No secrets or session material are passed to the page or the agent.
use serde_json::Value;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Login,
    Network,
    Service,
    Denied,
    Missing,
    Expired,
    Invalid,
    Unknown,
    Revoked,
}

/// The path and optional referer are absolute paths on the configured site.
/// No arbitrary URL, headers, redirection, or unbounded response stream.
pub struct Request<'a> {
    pub path: &'a str,
    pub cookie: Option<&'a str>,
    pub form: Option<&'a [(String, String)]>,
    pub referer: Option<&'a str>,
    pub timeout: Duration,
    pub limit: usize,
    pub image: bool,
}

#[derive(Default)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    pub content_type: String,
    pub location: String,
    pub cookies: Vec<String>,
}

/// Valid for one invocation. Do not retain the password. The host enforces
/// authority, target and time limits on every request.
pub trait Transport {
    fn base_path(&self) -> &str;
    fn account(&self) -> &str;
    fn secret(&self) -> &str;
    fn allow_write(&self) -> bool;
    fn write_id(&self) -> &str;
    fn local(&self) -> bool;
    fn send(&mut self, request: Request<'_>) -> Result<Response, Error>;
}

/// One instance per approved installation and connection revision. The
/// result uses the same bounded task protocol as the process adapter.
pub trait Session: Send {
    /// Remaining validity of this login. None means no cached credentials.
    fn remaining(&self) -> Option<Duration> {
        None
    }

    fn dispatch(
        &mut self,
        http: &mut dyn Transport,
        method: &str,
        task: &Value,
    ) -> Result<Value, Error>;
}

/// A linked adapter can replace only the exact signed-off source snapshots
/// listed here. A matching name alone is never a credential grant.
#[derive(Clone, Copy)]
pub struct Registration {
    pub plugin: &'static str,
    pub source: &'static str,
    pub fingerprints: &'static [&'static str],
    /// Change this identifier on incompatible authentication changes.
    pub revision: &'static str,
    /// Canonicalize a pasted login page to its deployment directory.
    pub site_path: fn(&str) -> String,
    /// POSTs outside the listed authentication endpoints require a
    /// confirmed write, and can be issued at most once per invocation.
    pub login_paths: &'static [&'static str],
    pub create: fn() -> Box<dyn Session>,
}
