//! Finds the test command a project already uses and runs it in a sandbox that
//! may write only inside the candidate copy and a per-project cache, with no
//! network beyond loopback.
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use crate::{Error, Result};

const PROFILE: &str = r#"
(version 1)
(allow default)
(deny network-outbound)
(allow network-outbound (remote ip "localhost:*") (remote unix-socket))
(deny file-write*)
(allow file-write* (subpath (param "WORK")) (subpath (param "TMP")) (subpath (param "CACHE"))
  (literal "/dev/null") (literal "/dev/zero") (literal "/dev/dtracehelper")
  (regex #"^/dev/tty") (regex #"^/dev/fd/"))
"#;

/// Credentials a test run never needs to read.
const SECRETS: [&str; 10] = [
    ".ssh",
    ".aws",
    ".gnupg",
    ".netrc",
    ".config/gh",
    ".docker",
    ".pi",
    ".codex",
    ".claude",
    "Library/Keychains",
];

pub(super) const OUTPUT_TAIL: u64 = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Cargo,
    Go,
    Node,
    Python,
}

const ORDER: [Kind; 4] = [Kind::Cargo, Kind::Go, Kind::Node, Kind::Python];

/// A test command found from the project's own manifests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestCommand {
    kind: Kind,
    program: PathBuf,
    args: Vec<String>,
    display: String,
}

impl TestCommand {
    pub fn display(&self) -> &str {
        &self.display
    }

    fn limit(&self) -> Duration {
        match self.kind {
            Kind::Cargo => Duration::from_secs(30 * 60),
            _ => Duration::from_secs(10 * 60),
        }
    }
}

/// What the project offers, read once from the committed tree.
pub(super) struct Project<'a> {
    pub root: &'a Path,
    pub tracked: &'a BTreeSet<String>,
    pub read: &'a dyn Fn(&str) -> Option<String>,
    pub path: &'a OsStr,
}

impl Project<'_> {
    /// Picks the ecosystem of the files being changed, else the first one the project has.
    pub fn detect(&self, files: &[String]) -> Result<TestCommand> {
        self.detect_with_probe(files, true)
    }

    fn detect_with_probe(&self, files: &[String], probe: bool) -> Result<TestCommand> {
        let mut wanted: Vec<Kind> = files.iter().filter_map(|file| kind_of(file)).collect();
        wanted.extend(ORDER);
        let mut last = Error::Invalid("isolated test command");
        let mut tried = BTreeSet::new();
        for kind in wanted {
            if !tried.insert(kind as u8) {
                continue;
            }
            match self.command(kind, files, probe) {
                Ok(Some(command)) => return Ok(command),
                Ok(None) => {}
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    // Scope a worker to matching root-level Python tests only when every
    // edited file has an unambiguous test. The parent still runs the suite.
    pub(super) fn member_command(&self, files: &[String]) -> Result<TestCommand> {
        let mut command = self.detect_with_probe(files, false)?;
        if command.kind == Kind::Python {
            let mut tests = BTreeSet::new();
            for path in files {
                let Some(stem) = path.strip_suffix(".py").filter(|s| {
                    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                }) else {
                    return Ok(command);
                };
                let name = if stem.starts_with("test_") {
                    path.clone()
                } else {
                    format!("test_{stem}.py")
                };
                if !self.has(&name) {
                    return Ok(command);
                }
                tests.insert(name);
            }
            for name in tests {
                command.display.push(' ');
                command.display.push_str(&name);
                command.args.push(name);
            }
        }
        Ok(command)
    }

    fn has(&self, path: &str) -> bool {
        self.tracked.contains(path)
    }

    fn command(&self, kind: Kind, files: &[String], probe: bool) -> Result<Option<TestCommand>> {
        match kind {
            Kind::Cargo if self.has("Cargo.toml") => {
                let mut args = vec!["test".to_owned()];
                let crates: BTreeSet<String> = files
                    .iter()
                    .filter(|file| file.ends_with(".rs") || file.ends_with("Cargo.toml"))
                    .filter_map(|file| self.crate_of(file))
                    .collect();
                for name in crates {
                    args.extend(["-p".to_owned(), name]);
                }
                self.tool(kind, "cargo", args).map(Some)
            }
            Kind::Go if self.has("go.mod") => self
                .tool(kind, "go", vec!["test".into(), "./...".into()])
                .map(Some),
            Kind::Node if self.has("package.json") => {
                let manifest: serde_json::Value = (self.read)("package.json")
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default();
                let script = manifest["scripts"]["test"].as_str().unwrap_or_default();
                if script.trim().is_empty() || script.contains("no test specified") {
                    return Ok(None);
                }
                let declares = ["dependencies", "devDependencies"].iter().any(|key| {
                    manifest[key]
                        .as_object()
                        .is_some_and(|deps| !deps.is_empty())
                });
                if declares && !self.root.join("node_modules").is_dir() {
                    return Err(Error::Invalid("isolated dependencies"));
                }
                let manager = if self.has("pnpm-lock.yaml") {
                    "pnpm"
                } else if self.has("yarn.lock") {
                    "yarn"
                } else if self.has("bun.lock") || self.has("bun.lockb") {
                    "bun"
                } else {
                    "npm"
                };
                self.tool(kind, manager, vec!["test".into()]).map(Some)
            }
            Kind::Python => self.python(probe),
            _ => Ok(None),
        }
    }

    fn python(&self, probe: bool) -> Result<Option<TestCommand>> {
        let tests = self
            .tracked
            .iter()
            .any(|path| path.ends_with(".py") && super::unit_test_input(path));
        if !tests {
            return Ok(None);
        }
        let venv = [".venv", "venv"]
            .into_iter()
            .map(|dir| (dir, self.root.join(dir).join("bin/python")))
            .find(|(_, python)| python.is_file());
        let (program, shown) = match &venv {
            Some((dir, python)) => (python.clone(), format!("{dir}/bin/python")),
            None => (
                find(self.path, "python3").ok_or(Error::Invalid("isolated test tool"))?,
                "python3".to_owned(),
            ),
        };
        let configured = self.has("pytest.ini")
            || self
                .tracked
                .iter()
                .any(|path| path.ends_with("conftest.py"))
            || [
                ("pyproject.toml", "pytest"),
                ("setup.cfg", "[tool:pytest]"),
                ("tox.ini", "[pytest]"),
            ]
            .into_iter()
            .chain(
                self.tracked
                    .iter()
                    .filter(|path| path.starts_with("requirements") && path.ends_with(".txt"))
                    .map(|path| (path.as_str(), "pytest")),
            )
            .any(|(file, mark)| (self.read)(file).is_some_and(|text| text.contains(mark)));
        let pytest = configured
            && (!probe
                || Command::new(&program)
                    .args(["-I", "-c", "import pytest"])
                    .current_dir("/")
                    .env_clear()
                    .env("PATH", self.path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success()));
        let module = if pytest { "pytest" } else { "unittest" };
        Ok(Some(TestCommand {
            kind: Kind::Python,
            program,
            args: vec!["-m".into(), module.into()],
            display: format!("{shown} -m {module}"),
        }))
    }

    fn tool(&self, kind: Kind, name: &str, args: Vec<String>) -> Result<TestCommand> {
        let program = find(self.path, name).ok_or(Error::Invalid("isolated test tool"))?;
        Ok(TestCommand {
            kind,
            program,
            display: std::iter::once(name)
                .chain(args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" "),
            args,
        })
    }

    /// The package that owns `file`: the nearest committed Cargo.toml with a [package] name.
    fn crate_of(&self, file: &str) -> Option<String> {
        let mut dir = Path::new(file).parent();
        while let Some(current) = dir {
            let manifest = current.join("Cargo.toml");
            let manifest = manifest.to_str()?;
            if self.has(manifest) {
                return package_name(&(self.read)(manifest)?);
            }
            dir = current.parent();
        }
        None
    }
}

fn kind_of(file: &str) -> Option<Kind> {
    let ext = Path::new(file).extension()?.to_str()?;
    Some(match ext {
        "rs" => Kind::Cargo,
        "go" => Kind::Go,
        "py" => Kind::Python,
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "vue" | "svelte" => {
            Kind::Node
        }
        _ => return None,
    })
}

fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some(value) = line.strip_prefix("name") else {
            continue;
        };
        let value = value.trim_start().strip_prefix('=')?.trim();
        let name = value.trim_matches('"').trim_matches('\'');
        return (!name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
        .then(|| name.to_owned());
    }
    None
}

pub(super) fn find(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|meta| {
                use std::os::unix::fs::PermissionsExt;
                meta.is_file() && meta.permissions().mode() & 0o111 != 0
            })
        })
}

/// Where compiled artifacts survive between runs, so a second check is incremental.
fn cache_dir(project: &Path) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or(Error::State)?;
    let key = format!(
        "{:x}",
        Sha256::digest(project.as_os_str().as_encoded_bytes())
    );
    let dir = PathBuf::from(home)
        .join("Library/Caches/Peregrine/isolated")
        .join(&key[..16]);
    fs::create_dir_all(&dir)?;
    Ok(dir.canonicalize()?)
}

/// Copies installed Node packages next to the candidate; they are not committed.
fn link_dependencies(command: &TestCommand, project: &Path, work: &Path) -> Result<()> {
    if command.kind != Kind::Node {
        return Ok(());
    }
    let source = project.join("node_modules");
    let target = work.join("node_modules");
    if !source.is_dir() || target.exists() {
        return Ok(());
    }
    let cloned = Command::new("/bin/cp")
        .args(["-c", "-R"])
        .arg(&source)
        .arg(&target)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success();
    if !cloned {
        let _ = fs::remove_dir_all(&target);
        std::os::unix::fs::symlink(&source, &target)?;
    }
    Ok(())
}

/// Runs the command in `work`. Returns whether it passed (`None` after the
/// time limit) and the end of its output.
pub(super) fn run(
    command: &TestCommand,
    project: &Path,
    work: &Path,
    scratch: &Path,
    path: &OsStr,
) -> Result<(Option<bool>, String)> {
    run_cancellable(command, project, work, scratch, path, None)
}

pub(super) fn run_cancellable(
    command: &TestCommand,
    project: &Path,
    work: &Path,
    scratch: &Path,
    path: &OsStr,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(Option<bool>, String)> {
    let cancelled = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire));
    if cancelled() {
        return Ok((None, String::new()));
    }
    link_dependencies(command, project, work)?;
    let cache = if cancel.is_some() {
        let dir = scratch.join("cache");
        fs::create_dir_all(&dir)?;
        dir.canonicalize()?
    } else {
        cache_dir(project)?
    };
    let tmp = scratch.join("tmp");
    fs::create_dir_all(&tmp)?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or(Error::State)?);
    let log_path = scratch.join("test-output.log");
    let log = File::create(&log_path)?;

    let mut sandbox = Command::new("/usr/bin/sandbox-exec");
    let mut profile = PROFILE.to_owned();
    for (name, value) in [("WORK", work), ("TMP", &tmp), ("CACHE", &cache)] {
        sandbox.arg("-D").arg(define(name, value)?);
    }
    for (index, secret) in SECRETS.iter().enumerate() {
        let name = format!("SECRET_{index}");
        sandbox.arg("-D").arg(define(&name, &home.join(secret))?);
        profile.push_str(&format!("\n(deny file-read* (subpath (param \"{name}\")))"));
    }
    sandbox
        .args(["-p", &profile])
        .arg(&command.program)
        .args(&command.args)
        .current_dir(work)
        .env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env("LANG", "en_US.UTF-8")
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("CARGO_TARGET_DIR", cache.join("target"))
        .env("CARGO_NET_OFFLINE", "true")
        .env("GOCACHE", cache.join("go-build"))
        .env("GOPROXY", "off")
        .env("GOTOOLCHAIN", "local")
        .env("npm_config_cache", cache.join("npm"))
        .env("PYTHONDONTWRITEBYTECODE", "1");
    for name in ["CARGO_HOME", "RUSTUP_HOME", "GOPATH", "GOROOT"] {
        if let Some(value) = std::env::var_os(name) {
            sandbox.env(name, value);
        }
    }
    let mut child = sandbox
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()?;
    let deadline = Instant::now() + command.limit();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline || cancelled() {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ok((status.map(|status| status.success()), tail(&log_path)?))
}

fn define(name: &str, value: &Path) -> Result<OsString> {
    let value = value.to_str().ok_or(Error::State)?;
    Ok(format!("{name}={value}").into())
}

fn tail(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(OUTPUT_TAIL)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project<'a>(
        root: &'a Path,
        tracked: &'a BTreeSet<String>,
        read: &'a dyn Fn(&str) -> Option<String>,
        path: &'a OsStr,
    ) -> Project<'a> {
        Project {
            root,
            tracked,
            read,
            path,
        }
    }

    #[test]
    fn cargo_tests_only_the_packages_that_own_changed_files() {
        let tracked: BTreeSet<String> = [
            "Cargo.toml",
            "crates/core/Cargo.toml",
            "crates/core/src/lib.rs",
            "crates/app/Cargo.toml",
            "crates/app/src/main.rs",
            "web/package.json",
        ]
        .map(String::from)
        .into();
        let read = |path: &str| {
            Some(match path {
                "Cargo.toml" => "[workspace]\nmembers = [\"crates/*\"]\n".to_owned(),
                "crates/core/Cargo.toml" => "[package]\nname = \"core-lib\"\n".to_owned(),
                "crates/app/Cargo.toml" => {
                    "[package]\nname = 'app'\n[dependencies]\nname = \"x\"\n".to_owned()
                }
                _ => return None,
            })
        };
        let bin = tempfile::tempdir().unwrap();
        let cargo = bin.path().join("cargo");
        fs::write(&cargo, "").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
        let path = bin.path().as_os_str();
        let root = Path::new("/nonexistent");
        let project = project(root, &tracked, &read, path);
        let both = project
            .detect(&[
                "crates/core/src/lib.rs".into(),
                "crates/app/src/main.rs".into(),
            ])
            .unwrap();
        assert_eq!(both.display(), "cargo test -p app -p core-lib");
        assert_eq!(both.program, cargo);
        assert_eq!(project.detect(&[]).unwrap().display(), "cargo test");
        let empty = OsString::new();
        let missing = Project {
            path: &empty,
            ..project
        };
        assert!(matches!(
            missing.detect(&["crates/core/src/lib.rs".into()]),
            Err(Error::Invalid("isolated test tool"))
        ));
    }

    #[test]
    fn node_uses_the_lockfile_manager_and_needs_installed_packages() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        for tool in ["pnpm", "npm"] {
            fs::write(bin.join(tool), "").unwrap();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(bin.join(tool), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let tracked: BTreeSet<String> = ["package.json", "pnpm-lock.yaml", "src/a.ts"]
            .map(String::from)
            .into();
        let script = std::cell::Cell::new("vitest run");
        let deps = std::cell::Cell::new("{\"vitest\":\"^2\"}");
        let read = |path: &str| {
            (path == "package.json").then(|| {
                format!(
                    "{{\"scripts\":{{\"test\":\"{}\"}},\"devDependencies\":{}}}",
                    script.get(),
                    deps.get()
                )
            })
        };
        let project = project(root.path(), &tracked, &read, bin.as_os_str());
        assert!(matches!(
            project.detect(&["src/a.ts".into()]),
            Err(Error::Invalid("isolated dependencies"))
        ));
        fs::create_dir(root.path().join("node_modules")).unwrap();
        assert_eq!(
            project.detect(&["src/a.ts".into()]).unwrap().display(),
            "pnpm test"
        );
        fs::remove_dir(root.path().join("node_modules")).unwrap();
        deps.set("{}");
        script.set("node --test");
        assert_eq!(
            project.detect(&["src/a.ts".into()]).unwrap().display(),
            "pnpm test"
        );
        script.set("echo \\\"Error: no test specified\\\" && exit 1");
        assert!(project.detect(&["src/a.ts".into()]).is_err());
    }

    #[test]
    fn python_falls_back_to_unittest_without_pytest_setup() {
        let tracked: BTreeSet<String> = ["pagination.py", "test_pagination.py"]
            .map(String::from)
            .into();
        let read = |_: &str| None;
        let path = OsString::from("/usr/bin:/bin");
        let project = project(Path::new("/nonexistent"), &tracked, &read, &path);
        let command = project.detect(&["pagination.py".into()]).unwrap();
        assert_eq!(command.display(), "python3 -m unittest");
        let tracked: BTreeSet<String> = ["pagination.py"].map(String::from).into();
        let project = Project {
            tracked: &tracked,
            ..project
        };
        assert!(project.detect(&["pagination.py".into()]).is_err());
    }

    #[test]
    fn sandboxed_tests_write_only_inside_the_copy() {
        let scratch = tempfile::tempdir_in("/private/tmp").unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let work = scratch.join("work");
        fs::create_dir(&work).unwrap();
        let outside = scratch.join("outside");
        let command = TestCommand {
            kind: Kind::Python,
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!(
                    "echo inside > inside && echo ok; (echo x > {}) 2>/dev/null && exit 3; /usr/bin/curl -s -m 3 https://example.com >/dev/null && exit 4; exit 0",
                    outside.display()
                ),
            ],
            display: String::new(),
        };
        let (passed, output) = run(
            &command,
            &work,
            &work,
            &scratch,
            OsStr::new("/usr/bin:/bin"),
        )
        .unwrap();
        assert_eq!(passed, Some(true), "{output}");
        assert!(output.contains("ok"));
        assert!(work.join("inside").exists());
        assert!(!outside.exists());
    }
}
