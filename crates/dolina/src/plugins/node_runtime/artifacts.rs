//! The publisher pins a subset of https://nodejs.org/dist/v<VERSION>/SHASUMS256.txt.
//! Plugins can request a version range, never a URL, digest or extraction path.
use flate2::read::GzDecoder;
use semver::Version;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const PINS: &str = include_str!("artifacts/SHASUMS256.txt");
const MAX_DOWNLOAD: u64 = 96 * 1024 * 1024;
const MAX_EXPANDED: u64 = 512 * 1024 * 1024;
const MAX_FILES: usize = 12_000;

fn platform() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64.tar.gz",
        ("macos", "x86_64") => "darwin-x64.tar.gz",
        ("linux", "aarch64") if cfg!(target_env = "gnu") => "linux-arm64.tar.gz",
        ("linux", "x86_64") if cfg!(target_env = "gnu") => "linux-x64.tar.gz",
        ("windows", "aarch64") => "win-arm64.zip",
        ("windows", "x86_64") => "win-x64.zip",
        _ => return None,
    })
}

fn pins(platform: Option<&str>) -> impl Iterator<Item = (Version, &'static str)> {
    PINS.lines().filter_map(move |line| {
        let (digest, filename) = line.split_once("  ")?;
        let version = filename
            .strip_prefix("node-v")?
            .strip_suffix(platform?)?
            .strip_suffix('-')?;
        Some((Version::parse(version).ok()?, digest))
    })
}

pub(super) fn available() -> Vec<Version> {
    let mut versions: Vec<_> = pins(platform()).map(|(version, _)| version).collect();
    versions.sort_unstable_by(|a, b| b.cmp(a));
    versions
}

pub(super) fn fingerprint(version: &Version) -> Option<&'static str> {
    pins(platform())
        .find(|(v, _)| v == version)
        .map(|(_, digest)| digest)
}

pub(super) fn install(version: &Version, staging: &Path) -> Result<(), String> {
    let pin = fingerprint(version).ok_or("当前系统没有对应的受信任 Node 发行包")?;
    let target = platform().ok_or("当前系统不支持下载 Node")?;
    let name = format!("node-v{version}-{target}");
    if !staging.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !fs::read_dir(staging).is_ok_and(|mut entries| entries.next().is_none())
    {
        return Err("Node 暂存目录必须是空目录".into());
    }
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(true)
        .connect_timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("无法准备 Node 下载 ({e})"))?;
    let mut archive = download(
        |remaining| {
            let response = client
                .get(format!("https://nodejs.org/dist/v{version}/{name}"))
                .timeout(remaining)
                .send()
                .map_err(|e| {
                    if e.is_timeout() || e.is_connect() {
                        io::Error::new(io::ErrorKind::ConnectionAborted, e)
                    } else {
                        io::Error::other(e)
                    }
                })?;
            let status = response.status();
            if status != reqwest::StatusCode::OK {
                let kind = match status.as_u16() {
                    502..=504 => io::ErrorKind::ConnectionAborted,
                    _ => io::ErrorKind::Other,
                };
                return Err(io::Error::new(kind, format!("HTTP {}", status.as_u16())));
            }
            let length = response.content_length();
            verified(response, length, pin, staging, MAX_DOWNLOAD)
        },
        Duration::from_millis(600),
    )
    .map_err(|e| format!("Node {version} 下载或校验失败 ({e})"))?;
    let result = if let Some(prefix) = name.strip_suffix(".zip") {
        unzip(&mut archive, prefix, staging)
    } else {
        untar(&mut archive, name.trim_end_matches(".tar.gz"), staging)
    };
    result
        .and_then(|_| finish(staging, version))
        .map_err(|e| format!("无法安装 Node {version} ({e})"))
}

// One retry for interrupted transport only, sharing the original deadline.
// Each attempt owns a new temporary file. Never retry a failed digest,
// extraction, local I/O error or an unsupported HTTP response.
fn download(
    mut attempt: impl FnMut(Duration) -> io::Result<File>,
    pause: Duration,
) -> io::Result<File> {
    let budget = Duration::from_secs(180);
    let started = std::time::Instant::now();
    match attempt(budget) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionAborted | io::ErrorKind::UnexpectedEof
            ) =>
        {
            if started.elapsed() + pause >= budget {
                return Err(error);
            }
            std::thread::sleep(pause);
            let remaining = budget.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                Err(error)
            } else {
                attempt(remaining)
            }
        }
        result => result,
    }
}

// Bound streamed responses even without a Content-Length. No parser sees
// unverified bytes, and the private temporary file never becomes a cache hit.
fn verified(
    mut src: impl Read,
    length: Option<u64>,
    pin: &str,
    staging: &Path,
    limit: u64,
) -> io::Result<File> {
    if length.is_some_and(|n| n > limit) {
        return Err(io::Error::other("下载文件超限"));
    }
    let mut file = tempfile::tempfile_in(staging)?;
    let mut sha = Sha256::new();
    let mut total = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = src
            .read(&mut buf)
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionAborted, e))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limit {
            return Err(io::Error::other("下载文件超限"));
        }
        sha.update(&buf[..n]);
        file.write_all(&buf[..n])?;
    }
    if length.is_some_and(|n| n > total) {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "下载中断"));
    }
    if length.is_some_and(|n| n != total) || format!("{:x}", sha.finalize()) != pin {
        return Err(io::Error::other("Node 发行包 SHA-256 或长度不匹配"));
    }
    file.rewind()?;
    Ok(file)
}

// Map only regular files from the exact distribution root. Never honor
// permissions, links, npm configuration or executables from other directories.
fn destination(raw: &[u8], prefix: &str, is_dir: bool) -> io::Result<Option<PathBuf>> {
    let bad = || io::Error::other("Node 发行包路径无效");
    let name = std::str::from_utf8(raw).map_err(|_| bad())?;
    let name = if is_dir {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    let mut parts = name.split('/');
    if parts.next() != Some(prefix) || name.len() > 1024 {
        return Err(bad());
    }
    let mut local = PathBuf::new();
    for part in parts {
        if part.is_empty()
            || part.ends_with('.')
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@+._-".contains(&b))
        {
            return Err(bad());
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(stem.as_str(), "prn" | "aux" | "con" | "nul")
            || (stem.len() == 4
                && (stem.starts_with("com") || stem.starts_with("lpt"))
                && stem.as_bytes()[3].is_ascii_digit())
        {
            return Err(bad());
        }
        if part == ".npmrc" {
            return Ok(None);
        }
        local.push(part);
    }
    if is_dir {
        return Ok(None);
    }
    if local.as_os_str().is_empty() {
        return Err(bad());
    }
    if local == Path::new("node.exe") {
        local = PathBuf::from("bin/node.exe");
    }
    if local.starts_with("node_modules/npm") {
        local = Path::new("lib").join(local);
    }
    Ok((local == Path::new("LICENSE")
        || local == Path::new("bin/node")
        || local == Path::new("bin/node.exe")
        || local.starts_with("lib/node_modules/npm"))
    .then_some(local))
}

fn write_entry(path: &Path, src: impl Read, size: u64) -> io::Result<()> {
    if size > MAX_EXPANDED {
        return Err(io::Error::other("Node 发行包文件超限"));
    }
    fs::create_dir_all(path.parent().ok_or_else(|| io::Error::other("路径无效"))?)?;
    let mut file = File::create_new(path)?;
    if io::copy(&mut src.take(size + 1), &mut file)? != size {
        return Err(io::Error::other("Node 发行包文件长度不符"));
    }
    Ok(())
}

fn untar(src: impl Read, prefix: &str, root: &Path) -> io::Result<()> {
    let mut pkg = tar::Archive::new(GzDecoder::new(src).take(MAX_EXPANDED + 1));
    for (i, entry) in pkg.entries()?.enumerate() {
        if i >= MAX_FILES {
            return Err(io::Error::other("Node 发行包文件过多"));
        }
        let mut entry = entry?;
        let ty = entry.header().entry_type();
        if let Some(path) = destination(&entry.path_bytes(), prefix, ty.is_dir())? {
            if !ty.is_file() {
                return Err(io::Error::other("Node 发行包中存在非常规文件"));
            }
            let size = entry.size();
            write_entry(&root.join(path), &mut entry, size)?;
        }
    }
    // Consume padding and require a valid gzip trailer.
    let mut rest = pkg.into_inner();
    io::copy(&mut rest, &mut io::sink())?;
    if rest.limit() == 0 {
        return Err(io::Error::other("Node 发行包解压超限"));
    }
    Ok(())
}

fn unzip(src: impl Read + Seek, prefix: &str, root: &Path) -> io::Result<()> {
    let mut pkg = zip::ZipArchive::new(src)?;
    if pkg.len() > MAX_FILES
        || pkg
            .decompressed_size()
            .is_none_or(|n| n > MAX_EXPANDED as u128)
    {
        return Err(io::Error::other("Node 发行包解压超限"));
    }
    for i in 0..pkg.len() {
        let mut entry = pkg.by_index(i)?;
        if let Some(path) = destination(entry.name_raw(), prefix, entry.is_dir())? {
            if !entry.is_file() || entry.is_symlink() {
                return Err(io::Error::other("Node 发行包中存在非常规文件"));
            }
            let size = entry.size();
            write_entry(&root.join(path), &mut entry, size)?;
        }
    }
    Ok(())
}

fn finish(root: &Path, version: &Version) -> io::Result<()> {
    let bin = root.join("bin");
    let windows = cfg!(windows);
    let node = bin.join(if windows { "node.exe" } else { "node" });
    let npm = bin.join(if windows { "npm.cmd" } else { "npm" });
    let npm_cli = root.join("lib/node_modules/npm/bin/npm-cli.js");
    for path in [
        &node,
        &npm_cli,
        &root.join("LICENSE"),
        &root.join("lib/node_modules/npm/LICENSE"),
    ] {
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            return Err(io::Error::other("Node 发行包不完整"));
        }
    }
    let script = if windows {
        "@echo off\r\n\"%~dp0node.exe\" \"%~dp0..\\lib\\node_modules\\npm\\bin\\npm-cli.js\" %*\r\n"
    } else {
        "#!/bin/sh\nbin=\"$(dirname \"$0\")\"\nexec \"$bin/node\" \"$bin/../lib/node_modules/npm/bin/npm-cli.js\" \"$@\"\n"
    };
    File::create_new(&npm)?.write_all(script.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&node, &npm] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
    }
    let temp = tempfile::tempdir()?;
    let probe = |args: &[&str]| -> io::Result<String> {
        let mut command = Command::new(&node);
        command
            .env_clear()
            .current_dir(temp.path())
            .env("HOME", temp.path())
            .env("USERPROFILE", temp.path())
            .env("npm_config_offline", "true")
            .args(args);
        #[cfg(windows)]
        if let Some(windows) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", windows);
        }
        let out = command.output()?;
        if !out.status.success() {
            return Err(io::Error::other("Node 或 npm 启动检查失败"));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    if probe(&["--version"])? != format!("v{version}")
        || Version::parse(&probe(&[
            npm_cli
                .to_str()
                .ok_or_else(|| io::Error::other("npm 路径不是 UTF-8"))?,
            "--version",
        ])?)
        .is_err()
    {
        return Err(io::Error::other("Node 或 npm 版本检查失败"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "artifacts/tests.rs"]
mod tests;
