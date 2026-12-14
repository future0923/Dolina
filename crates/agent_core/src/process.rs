//! One agent child process speaking JSON lines on stdin and stdout.
//!
//! Plain threads do the blocking pipe I/O and hand lines over through a
//! runtime-agnostic channel, so any executor (GPUI's included) can await them.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::agent::Spawn;

/// What a process produces, in order. `Exit` comes last.
#[derive(Debug, Clone)]
pub enum Output {
    /// One stdout line, parsed, stamped when it was read.
    Frame { at: u64, frame: Value },
    /// One stderr line. Agents write warnings and diagnostics there.
    Stderr(String),
    Exit(Option<i32>),
}

/// Handle to one running process. Cheap to clone; the process is killed when the last handle goes.
#[derive(Clone)]
pub struct Process {
    inner: Arc<Inner>,
}

struct Inner {
    stdin: Mutex<Option<ChildStdin>>,
    child: Arc<Mutex<Child>>,
}

impl Process {
    pub fn spawn(spawn: &Spawn) -> std::io::Result<(Process, async_channel::Receiver<Output>)> {
        Self::spawn_child(spawn, true, None)
    }

    /// A host that needs no inherited environment (e.g. an embedded script runtime).
    pub fn spawn_clean(spawn: &Spawn) -> std::io::Result<(Process, async_channel::Receiver<Output>)> {
        Self::spawn_child(spawn, false, None)
    }

    /// Untrusted protocol framing: clean environment, bounded queue and line
    /// reader, no stderr or malformed-frame logging. Kills on invalid frames.
    /// This does not restrict the executable's filesystem or OS permissions.
    pub fn spawn_clean_protocol(spawn: &Spawn, max_frame: usize) -> std::io::Result<(Process, async_channel::Receiver<Output>)> {
        Self::spawn_child(spawn, false, Some(max_frame))
    }

    fn launch_command(spawn: &Spawn, inherit_env: bool) -> Command {
        let mut command = Command::new(&spawn.program);
        if inherit_env {
            command.env("PATH", crate::agent_path());
            for key in std::env::vars_os().map(|(key, _)| key).filter(|key| host_session_var(key)) {
                command.env_remove(key);
            }
        } else {
            command.env_clear();
        }
        command.args(&spawn.args)
            .envs(spawn.env.iter().map(|(key, value)| (key, value)))
            .current_dir(&spawn.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    pub(crate) fn spawn_stage(spawn: &Spawn, search: bool) -> std::io::Result<(Process, async_channel::Receiver<Output>, crate::runtime::SearchProbe)> {
        let mut command = Self::launch_command(spawn, true);
        let bundled = if search { crate::bundled_rg::attach(&mut command, spawn) } else { None };
        let (process, output) = Self::start(&mut command, None)?;
        Ok((process, output, crate::runtime::SearchProbe::with_bundle(&command, bundled)))
    }

    fn spawn_child(spawn: &Spawn, inherit_env: bool, frame_limit: Option<usize>) -> std::io::Result<(Process, async_channel::Receiver<Output>)> {
        Self::start(&mut Self::launch_command(spawn, inherit_env), frame_limit)
    }

    fn start(command: &mut Command, frame_limit: Option<usize>) -> std::io::Result<(Process, async_channel::Receiver<Output>)> {
        let mut child = spawn_with_child_signal_delivery(command)?;

        let closed = || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "missing pipe");
        let stdin = child.stdin.take().ok_or_else(closed)?;
        let stdout = child.stdout.take().ok_or_else(closed)?;
        let stderr = child.stderr.take().ok_or_else(closed)?;
        let child = Arc::new(Mutex::new(child));
        let (output_tx, output_rx) = if frame_limit.is_some() { async_channel::bounded(4) } else { async_channel::unbounded() };

        let stderr_tx = output_tx.clone();
        thread::Builder::new().name("agent-stderr".into()).spawn(move || {
            if frame_limit.is_some() {
                let _ = std::io::copy(&mut BufReader::new(stderr), &mut std::io::sink());
                return;
            }
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if stderr_tx.send_blocking(Output::Stderr(line)).is_err() {
                    break;
                }
            }
        })?;

        let reader_child = child.clone();
        thread::Builder::new().name("agent-stdout".into()).spawn(move || {
            if let Some(limit) = frame_limit {
                if !read_protocol(stdout, limit, &output_tx) && let Ok(mut child) = reader_child.lock() {
                    let _ = child.kill();
                }
            } else {
                read_stdout(stdout, &output_tx);
            }
            let code = wait_for_exit(&reader_child);
            let _ = output_tx.send_blocking(Output::Exit(code));
        })?;

        let inner = Arc::new(Inner { stdin: Mutex::new(Some(stdin)), child });
        Ok((Process { inner }, output_rx))
    }

    pub fn write(&self, frame: &Value) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(frame)?;
        line.push(b'\n');
        let mut stdin = self.inner.stdin.lock().unwrap();
        let stdin = stdin
            .as_mut()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the process is not running"))?;
        stdin.write_all(&line)?;
        stdin.flush()
    }

    /// Close stdin so the process exits on its own, and kill it if it is still
    /// running after `grace`. Blocks the calling thread for at most `grace`.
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

    /// Stop an upstream immediately, including one whose stdin writer is blocked.
    pub fn kill(&self) {
        if let Ok(mut child) = self.inner.child.lock() {
            let _ = child.kill();
        }
    }
}

/// Peregrine started from inside another agent (a Codex Desktop shell, say)
/// inherits that agent's per-session variables. Passed on, they make Peregrine's
/// own agents sign their threads as the parent app and reach its tool pipes.
/// The user's configuration (`CODEX_HOME`, keys, certificates) stays.
fn host_session_var(key: &std::ffi::OsStr) -> bool {
    const KEPT: [&str; 4] = ["CODEX_HOME", "CODEX_SQLITE_HOME", "CODEX_API_KEY", "CODEX_CA_CERTIFICATE"];
    key.to_str().is_some_and(|key| key.starts_with("CODEX_") && !KEPT.contains(&key))
}

fn read_protocol(stdout: impl Read, limit: usize, output: &async_channel::Sender<Output>) -> bool {
    let mut reader = BufReader::new(stdout);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match (&mut reader).take((limit as u64).saturating_add(1)).read_until(b'\n', &mut buffer) {
            Ok(0) => return true,
            Ok(_) if buffer.last() == Some(&b'\n') && buffer.len() <= limit.saturating_add(1) => {}
            _ => return false,
        }
        buffer.pop();
        if let Some(b'\r') = buffer.last() { buffer.pop(); }
        let Ok(frame) = serde_json::from_slice(&buffer) else { return false; };
        if output.send_blocking(Output::Frame { at: crate::now_ms(), frame }).is_err() { return false; }
    }
}

#[cfg(target_os = "macos")]
pub fn spawn_with_child_signal_delivery(command: &mut Command) -> std::io::Result<Child> {
    let mut child_signal = 0;
    let mut previous = 0;
    let child = unsafe {
        libc::sigemptyset(&mut child_signal);
        libc::sigaddset(&mut child_signal, libc::SIGCHLD);
        let result = libc::pthread_sigmask(libc::SIG_UNBLOCK, &child_signal, &mut previous);
        if result != 0 {
            return Err(std::io::Error::from_raw_os_error(result));
        }
        let child = command.spawn();
        libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
        child
    };
    child
}

#[cfg(not(target_os = "macos"))]
pub fn spawn_with_child_signal_delivery(command: &mut Command) -> std::io::Result<Child> {
    command.spawn()
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Closing stdin asks the process to exit. Kill it if it is still running.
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
fn read_stdout(stdout: impl Read, output: &async_channel::Sender<Output>) {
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
        match serde_json::from_str::<Value>(line) {
            Ok(frame) => {
                if output.send_blocking(Output::Frame { at: crate::now_ms(), frame }).is_err() {
                    return;
                }
            }
            Err(error) => log::warn!("unparseable agent output ({error}): {line}"),
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn parent_agent_session_vars_stay_out_of_agent_children() {
        use std::ffi::OsStr;
        for key in ["CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "CODEX_THREAD_ID", "CODEX_APP_TOOLS_PIPE_PATH", "CODEX_CI"] {
            assert!(host_session_var(OsStr::new(key)), "{key}");
        }
        for key in ["CODEX_HOME", "CODEX_API_KEY", "PATH", "OPENAI_API_KEY", "MY_CODEX_HOME"] {
            assert!(!host_session_var(OsStr::new(key)), "{key}");
        }
    }

    #[test]
    fn agent_child_receives_sigchld_from_its_subprocesses() {
        const PROBE: &str = "PEREGRINE_SIGCHLD_TEST_CHILD";
        if std::env::var_os(PROBE).is_some() {
            let mut mask = 0;
            unsafe {
                assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut mask), 0);
                assert_eq!(libc::sigismember(&mask, libc::SIGCHLD), 0);
            }
            return;
        }

        let mut mask = 0;
        let mut original = 0;
        let mut current = 0;
        unsafe {
            libc::sigemptyset(&mut mask);
            libc::sigaddset(&mut mask, libc::SIGCHLD);
            assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &mask, &mut original), 0);
        }
        let child = spawn_with_child_signal_delivery(Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "process::tests::agent_child_receives_sigchld_from_its_subprocesses"])
            .env(PROBE, "1").stdout(Stdio::piped()).stderr(Stdio::piped()));
        unsafe {
            assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, &original, &mut current), 0);
            assert_eq!(libc::sigismember(&current, libc::SIGCHLD), 1);
        }
        let output = child.unwrap().wait_with_output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    }
}
