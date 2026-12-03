//! One `pi --mode rpc` child process.
//!
//! Plain threads do the blocking pipe I/O and hand results over through
//! runtime-agnostic channels, so any executor (GPUI's included) can await them.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::protocol::{Command, ExtensionUiResponse, Incoming, Record, Response, parse_record};

#[derive(Debug)]
pub enum PiError {
    Io(std::io::Error),
    Json(serde_json::Error),
    /// pi answered with `success: false`.
    Command { command: String, message: String },
    /// The process exited before answering.
    Closed,
}

impl std::fmt::Display for PiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PiError::Io(error) => write!(f, "pi I/O error: {error}"),
            PiError::Json(error) => write!(f, "pi JSON error: {error}"),
            PiError::Command { command, message } => write!(f, "{command} failed: {message}"),
            PiError::Closed => write!(f, "pi process is not running"),
        }
    }
}

impl std::error::Error for PiError {}

impl From<std::io::Error> for PiError {
    fn from(error: std::io::Error) -> Self {
        PiError::Io(error)
    }
}

impl From<serde_json::Error> for PiError {
    fn from(error: serde_json::Error) -> Self {
        PiError::Json(error)
    }
}

#[derive(Debug, Clone)]
pub struct PiConfig {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    /// Extra CLI arguments after `--mode rpc`, such as `--extension <path>`.
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<Response>>>>;

/// Handle to one running pi process. Cheap to clone.
#[derive(Clone)]
pub struct PiClient {
    inner: Arc<Inner>,
}

struct Inner {
    stdin: Mutex<Option<ChildStdin>>,
    child: Arc<Mutex<Child>>,
    pending: Pending,
    next_id: AtomicU64,
}

impl PiClient {
    /// Start pi. The receiver yields events, extension UI requests, stderr
    /// lines, and finally `Incoming::Exited`.
    pub fn spawn(config: &PiConfig) -> Result<(PiClient, async_channel::Receiver<Incoming>), PiError> {
        let mut child = Process::new(&config.binary)
            .arg("--mode")
            .arg("rpc")
            .args(&config.args)
            .envs(config.env.iter().map(|(key, value)| (key, value)))
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdin = child.stdin.take().ok_or(PiError::Closed)?;
        let stdout = child.stdout.take().ok_or(PiError::Closed)?;
        let stderr = child.stderr.take().ok_or(PiError::Closed)?;
        let child = Arc::new(Mutex::new(child));

        let (incoming_tx, incoming_rx) = async_channel::unbounded();
        let pending: Pending = Arc::default();

        let stderr_tx = incoming_tx.clone();
        thread::Builder::new().name("pi-stderr".into()).spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if stderr_tx.send_blocking(Incoming::Log(line)).is_err() {
                    break;
                }
            }
        })?;

        let reader_pending = pending.clone();
        let reader_child = child.clone();
        thread::Builder::new().name("pi-stdout".into()).spawn(move || {
            read_stdout(stdout, &reader_pending, &incoming_tx);
            // Dropping the senders fails every request still waiting for a response.
            reader_pending.lock().unwrap().clear();
            let exit_code = wait_for_exit(&reader_child);
            let _ = incoming_tx.send_blocking(Incoming::Exited(exit_code));
        })?;

        let inner = Arc::new(Inner {
            stdin: Mutex::new(Some(stdin)),
            child,
            pending,
            next_id: AtomicU64::new(1),
        });
        Ok((PiClient { inner }, incoming_rx))
    }

    /// Send a command and wait for its response `data`.
    pub async fn request(&self, command: Command) -> Result<Value, PiError> {
        let id = format!("p{}", self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        let mut value = serde_json::to_value(&command)?;
        value["id"] = Value::String(id.clone());

        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id.clone(), tx);
        if let Err(error) = self.write_line(&value) {
            self.inner.pending.lock().unwrap().remove(&id);
            return Err(error);
        }

        let response = rx.await.map_err(|_| PiError::Closed)?;
        if response.success {
            Ok(response.data)
        } else {
            Err(PiError::Command {
                command: response.command,
                message: response.error.unwrap_or_default(),
            })
        }
    }

    /// `request`, then deserialize the response data.
    pub async fn request_as<T: DeserializeOwned>(&self, command: Command) -> Result<T, PiError> {
        let data = self.request(command).await?;
        Ok(serde_json::from_value(data)?)
    }

    pub fn respond_ui(&self, response: &ExtensionUiResponse) -> Result<(), PiError> {
        self.write_line(&serde_json::to_value(response)?)
    }

    /// Close stdin so pi exits on its own, and kill it if it is still running
    /// after `grace`. Blocks the calling thread for at most `grace`.
    pub fn shutdown(&self, grace: Duration) {
        self.inner.stdin.lock().unwrap().take();
        let deadline = Instant::now() + grace;
        loop {
            let mut child = self.inner.child.lock().unwrap();
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    return;
                }
                Ok(None) => {}
            }
            drop(child);
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.inner.child.lock().unwrap().try_wait(), Ok(None))
    }

    fn write_line(&self, value: &Value) -> Result<(), PiError> {
        let mut line = serde_json::to_vec(value)?;
        line.push(b'\n');
        let mut stdin = self.inner.stdin.lock().unwrap();
        let stdin = stdin.as_mut().ok_or(PiError::Closed)?;
        stdin.write_all(&line)?;
        stdin.flush()?;
        Ok(())
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Closing stdin asks pi to exit. Kill it if it is still running.
        self.stdin.get_mut().unwrap().take();
        let mut child = self.child.lock().unwrap();
        if let Ok(None) = child.try_wait() {
            let _ = child.kill();
        }
    }
}

/// Poll instead of `wait()` so the child lock is never held while blocking.
fn wait_for_exit(child: &Mutex<Child>) -> Option<i32> {
    loop {
        match child.lock().unwrap().try_wait() {
            Ok(Some(status)) => return status.code(),
            Err(_) => return None,
            Ok(None) => {}
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Split stdout on LF only. JSON strings may contain U+2028 and U+2029,
/// which are not record boundaries.
fn read_stdout(stdout: impl Read, pending: &Pending, incoming: &async_channel::Sender<Incoming>) {
    let mut reader = BufReader::with_capacity(64 * 1024, stdout);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buffer);
        let line = line.trim_end_matches('\n').trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        match parse_record(line) {
            Ok(Record::Response(response)) => {
                let waiter = response.id.as_ref().and_then(|id| pending.lock().unwrap().remove(id));
                match waiter {
                    Some(waiter) => {
                        let _ = waiter.send(response);
                    }
                    None => log::warn!("pi response without a waiter: {} {:?}", response.command, response.error),
                }
            }
            Ok(Record::Incoming(message)) => {
                if incoming.send_blocking(message).is_err() {
                    return;
                }
            }
            Err(error) => log::warn!("unparseable pi output ({error}): {line}"),
        }
    }
}
