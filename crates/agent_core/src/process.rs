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
        let mut command = Command::new(&spawn.program);
        command.args(&spawn.args)
            .env("PATH", crate::agent_path())
            .envs(spawn.env.iter().map(|(key, value)| (key, value)))
            .current_dir(&spawn.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_with_child_signal_delivery(&mut command)?;

        let closed = || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "missing pipe");
        let stdin = child.stdin.take().ok_or_else(closed)?;
        let stdout = child.stdout.take().ok_or_else(closed)?;
        let stderr = child.stderr.take().ok_or_else(closed)?;
        let child = Arc::new(Mutex::new(child));
        let (output_tx, output_rx) = async_channel::unbounded();

        let stderr_tx = output_tx.clone();
        thread::Builder::new().name("agent-stderr".into()).spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if stderr_tx.send_blocking(Output::Stderr(line)).is_err() {
                    break;
                }
            }
        })?;

        let reader_child = child.clone();
        thread::Builder::new().name("agent-stdout".into()).spawn(move || {
            read_stdout(stdout, &output_tx);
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
}

#[cfg(target_os = "macos")]
pub(crate) fn spawn_with_child_signal_delivery(command: &mut Command) -> std::io::Result<Child> {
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
pub(crate) fn spawn_with_child_signal_delivery(command: &mut Command) -> std::io::Result<Child> {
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
