//! Discover GUI-launched command-line tools without modifying process-wide PATH.
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

fn output(command: &mut Command, timeout: Duration) -> io::Result<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        // No version/PATH output needs to exceed this bound. Closing the pipe
        // also prevents a verbose process from exhausting memory.
        stdout.take(64 * 1024).read_to_end(&mut bytes)?;
        Ok::<_, io::Error>(String::from_utf8_lossy(&bytes).into_owned())
    });
    let until = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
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
        let result = output(
            Command::new(shell).args(["-lc", "printf '\\n__PEREGRINE_PATH__%s\\n' \"$PATH\""]),
            Duration::from_secs(2),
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
    let cli = if cfg!(windows) {
        format!("{cli}.exe")
    } else {
        cli.to_owned()
    };
    std::env::split_paths(agent_path())
        .map(|dir| dir.join(&cli))
        .find(|path| executable(path))
}

pub fn version(program: &Path) -> Result<String, String> {
    let out = output(
        Command::new(program)
            .arg("--version")
            .env("PATH", agent_path()),
        Duration::from_secs(3),
    )
    .map_err(|e| e.to_string())?;
    let line = out
        .lines()
        .find(|line| !line.trim().is_empty())
        .ok_or("工具没有报告版本")?;
    // The known CLIs return either a version or "<cli name> <version>".
    Ok(line.split_whitespace().last().unwrap_or(line).to_owned())
}
