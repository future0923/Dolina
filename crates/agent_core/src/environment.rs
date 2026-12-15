//! Discover GUI-launched command-line tools without modifying process-wide PATH.
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

pub fn probe_stdout(command: &mut Command, timeout: Duration, allowed_exit_codes: &[i32]) -> io::Result<String> {
    probe_stdout_bounded(command, timeout, allowed_exit_codes, 64 * 1024)
}

pub fn probe_stdout_bounded(command: &mut Command, timeout: Duration, allowed_exit_codes: &[i32], max_bytes: u64) -> io::Result<String> {
    let mut child = crate::process::spawn_with_child_signal_delivery(command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null()))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(max_bytes.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max_bytes {
            return Err(io::Error::other("探测输出过大"));
        }
        Ok::<_, io::Error>(String::from_utf8_lossy(&bytes).into_owned())
    });
    let until = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.code().is_some_and(|code| allowed_exit_codes.contains(&code)) {
                return Err(io::Error::other("探测命令退出失败"));
            }
            // Descendants of a login shell may have inherited stdout. Do
            // not exceed the deadline waiting for them to close it.
            if reader.is_finished() {
                return reader
                    .join()
                    .map_err(|_| io::Error::other("探测输出读取失败"))?;
            }
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "探测命令超时"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Login-shell PATH with the parent environment's entries kept first. This
/// makes explicit dev overrides (and shell-managed Node installations) work.
pub fn agent_path() -> &'static OsStr {
    static PATH: OnceLock<OsString> = OnceLock::new();
    PATH.get_or_init(|| {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let Some(shell) = std::env::var_os("SHELL").filter(|s| Path::new(s).is_absolute()) else {
            return inherited;
        };
        let marker = "__PEREGRINE_PATH__";
        let result = probe_stdout(
            Command::new(shell).args(["-lc", "printf '\\n__PEREGRINE_PATH__%s\\n' \"$PATH\""]),
            Duration::from_secs(2),
            &[0],
        );
        let Ok(result) = result else { return inherited };
        let Some(login) = result
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix(marker))
        else {
            return inherited;
        };
        let mut paths: Vec<PathBuf> = std::env::split_paths(&inherited)
            .filter(|p| p.is_absolute())
            .collect();
        for path in std::env::split_paths(login).filter(|p| p.is_absolute()) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        std::env::join_paths(paths).unwrap_or(inherited)
    })
}

pub fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

pub fn locate_command(cli: &str) -> Option<PathBuf> {
    std::env::split_paths(agent_path()).flat_map(|dir| {
        #[cfg(windows)]
        let paths = [dir.join(format!("{cli}.exe")), dir.join(format!("{cli}.cmd"))];
        #[cfg(not(windows))]
        let paths = [dir.join(cli)];
        paths
    }).find(|path| executable(path))
}

pub fn version(program: &Path) -> Result<String, String> {
    let out = probe_stdout(
        Command::new(program)
            .arg("--version")
            .env("PATH", agent_path()),
        Duration::from_secs(3),
        &[0],
    )
    .map_err(|e| e.to_string())?;
    let line = out
        .lines()
        .find(|line| !line.trim().is_empty())
        .ok_or("工具没有报告版本")?;
    // CLI names can precede or follow the version.
    Ok(line.split_whitespace().find(|word| {
        let part = word.trim_start_matches('v');
        part.split_once('.').is_some_and(|(major, tail)| {
            !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit())
                && tail.as_bytes().first().is_some_and(u8::is_ascii_digit)
        })
    }).unwrap_or(line).to_owned())
}
