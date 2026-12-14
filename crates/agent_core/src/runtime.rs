//! Launch-path hints only. No subprocesses, no directory enumeration, no permission decisions.
//! A probe belongs to one live stage. Replacing the stage drops the entire cache.
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::bundled_rg::BundledRg;
use serde::Serialize;
use sha2::{Digest, Sha256};

const BUDGET: Duration = Duration::from_millis(100);
const SHORT: Duration = Duration::from_secs(30);
const LONG: Duration = Duration::from_secs(300);
const NAMES: [&str; 3] = ["rg", "git", "grep"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    #[default]
    Unknown,
    Candidate,
    // Source affects the advice and cache identity, never the wire schema.
    #[serde(rename = "candidate")]
    Bundled,
    NotFound,
}

struct SearchPath {
    bundled: Option<BundledRg>,
    cwd: PathBuf,
    path: OsString,
    windows: bool,
    extensions: Option<OsString>,
}

pub(super) fn configured(command: &Command, name: &str) -> Option<OsString> {
    command
        .get_envs()
        .find(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case(OsStr::new(name))
            } else {
                *key == name
            }
        })
        .and_then(|(_, value)| value.map(OsStr::to_owned))
}

impl SearchPath {
    fn from_command(command: &Command) -> Self {
        // launch_command sets PATH explicitly. Never fall back to a different PATH.
        Self {
            bundled: None,
            cwd: command.get_current_dir().unwrap_or(Path::new("")).into(),
            path: configured(command, "PATH").unwrap_or_default(),
            windows: cfg!(windows),
            extensions: if cfg!(windows) {
                configured(command, "PATHEXT").or_else(|| std::env::var_os("PATHEXT"))
            } else {
                None
            },
        }
    }

    // Only a local correlation key. The extension checks it before using any hints.
    fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        for value in [
            self.cwd.as_os_str(),
            &self.path,
            self.extensions.as_deref().unwrap_or_default(),
        ] {
            hash.update(value.as_encoded_bytes());
            hash.update([0]);
        }
        format!("{:x}", hash.finalize())
    }

    fn suffixes(&self) -> Option<Vec<String>> {
        if !self.windows {
            return Some(vec![String::new()]);
        }
        // A shell can also prefer a PowerShell script or extensionless Git Bash shim.
        let mut suffixes = vec![String::new(), ".ps1".to_owned()];
        for ext in self.extensions.as_ref()?.to_str()?.split(';') {
            if suffixes.len() >= 18
                || !(2..=16).contains(&ext.len())
                || !ext.starts_with('.')
                || !ext[1..].bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return None;
            }
            suffixes.push(ext.to_ascii_lowercase());
        }
        suffixes.iter().any(|ext| ext == ".exe").then_some(suffixes)
    }

    fn lookup(&self, name: &str, deadline: Instant) -> State {
        let Some(suffixes) = self.suffixes() else {
            return State::Unknown;
        };
        if unsafe_dir(&self.cwd) || self.path.is_empty() {
            return State::Unknown;
        }
        let Ok(root) = self.cwd.canonicalize() else {
            return State::Unknown;
        };
        let dirs = self
            .windows
            .then(|| self.cwd.clone())
            .into_iter()
            .chain(std::env::split_paths(&self.path));
        for (index, dir) in dirs.enumerate() {
            if index >= 64 || unsafe_dir(&dir) {
                return State::Unknown;
            }
            for ext in &suffixes {
                if Instant::now() >= deadline {
                    return State::Unknown;
                }
                let file = dir.join(format!("{name}{ext}"));
                let meta = match file.symlink_metadata() {
                    Ok(meta) => meta,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return State::Unknown,
                };
                if name == "rg"
                    && let Some(bundle) = &self.bundled
                    && file == bundle.file
                {
                    // The install location may itself be below a .app. Only
                    // exempt this exact verified file, never another app's.
                    return if (!self.windows || (index != 0 && ext == ".exe"))
                        && bundle.matches(&file)
                        && file.canonicalize().is_ok_and(|p| !p.starts_with(&root))
                    {
                        State::Bundled
                    } else {
                        State::Unknown
                    };
                }
                if (self.windows && (index == 0 || ext != ".exe" || meta.is_symlink()))
                    || private(&file)
                    || file.starts_with(&self.cwd)
                {
                    return State::Unknown;
                }
                let Ok(target) = file.canonicalize() else {
                    return State::Unknown;
                };
                if target.starts_with(&root) || private(&target) || !crate::executable(&target) {
                    return State::Unknown;
                }
                return State::Candidate;
            }
        }
        State::NotFound
    }
}

fn unsafe_dir(dir: &Path) -> bool {
    let s = dir.as_os_str().as_encoded_bytes();
    !dir.is_absolute()
        || s.starts_with(b"//")
        || s.starts_with(br"\\")
        || dir
            .components()
            .any(|part| part == std::path::Component::ParentDir)
}

fn private(file: &Path) -> bool {
    file.components().any(|part| {
        let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        name.ends_with(".app")
            || matches!(
                name.as_str(),
                "windowsapps"
                    | "app.asar.unpacked"
                    | "codex-path"
                    | "peregrine-path"
                    | ".vscode"
                    | ".vscode-server"
                    | "node_modules"
                    | ".codex"
                    | ".cursor"
            )
    })
}

#[derive(Default)]
struct Cache {
    entries: [(State, Option<Instant>); 3],
    pending: bool,
}

struct Job {
    path: Arc<SearchPath>,
    cache: Weak<Mutex<Cache>>,
    deadline: Instant,
    stale: [bool; 3],
}

impl Job {
    fn run(self) {
        if self.cache.strong_count() == 0 {
            return;
        }
        let mut results = [State::Unknown; 3];
        for (i, name) in NAMES.iter().enumerate() {
            if self.stale[i] && Instant::now() < self.deadline {
                results[i] = self.path.lookup(name, self.deadline);
            }
        }
        let Some(cache) = self.cache.upgrade() else {
            return;
        };
        let mut cache = cache.lock().unwrap();
        let now = Instant::now();
        for (i, result) in results.into_iter().enumerate() {
            if self.stale[i] {
                let state = if now <= self.deadline {
                    result
                } else {
                    State::Unknown
                };
                cache.entries[i] = (
                    state,
                    Some(
                        now + if matches!(state, State::Candidate | State::Bundled) {
                            LONG
                        } else {
                            SHORT
                        },
                    ),
                );
            }
        }
        cache.pending = false;
    }
}

// A slow filesystem can strand at most two workers, never a UI or I/O thread.
fn queue() -> &'static async_channel::Sender<Job> {
    static POOL: OnceLock<async_channel::Sender<Job>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = async_channel::bounded::<Job>(8);
        for _ in 0..2 {
            let rx = rx.clone();
            let _ = std::thread::Builder::new()
                .name("search-probe".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv_blocking() {
                        job.run();
                    }
                });
        }
        tx
    })
}

/// Only fixed fields and enums may cross the model boundary. This describes
/// the local launcher, never a claim about an agent's sandbox or remote shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SearchSnapshot {
    rg: State,
    git: State,
    grep: State,
    mode: crate::PermissionMode,
}

impl SearchSnapshot {
    pub fn advise_bundled_rg(self) -> bool {
        self.rg == State::Bundled
            && !matches!(
                self.mode,
                crate::PermissionMode::ReadOnly | crate::PermissionMode::Plan
            )
    }

    pub fn text(self) -> String {
        let advice = if self.advise_bundled_rg() {
            "\nPeregrine 已提供 rg，启动路径已命中随包版本。以实际执行端权限为准。除非用户另有指定，Shell 默认用 rg -F 搜字面量、rg --files 找文件。查二进制先用 rg -a -F -b -o 定位，再限量读取附近字节。"
        } else {
            ""
        };
        format!(
            "Peregrine local launch PATH ({})\n{}\nThis current snapshot supersedes all prior tool states, including past answers. Only the launcher PATH was checked. Candidates are unverified. Respect actual tool permissions and prefer native search.{advice}",
            std::env::consts::OS,
            serde_json::to_string(&self).unwrap()
        )
    }
}

#[derive(Clone)]
pub struct SearchProbe {
    path: Arc<SearchPath>,
    fingerprint: String,
    cache: Arc<Mutex<Cache>>,
}

impl SearchProbe {
    pub fn new(command: &Command) -> Self {
        Self::with_bundle(command, None)
    }

    pub(crate) fn with_bundle(command: &Command, bundled: Option<BundledRg>) -> Self {
        let mut path = SearchPath::from_command(command);
        path.bundled = bundled;
        let probe = Self {
            fingerprint: path.fingerprint(),
            path: Arc::new(path),
            cache: Arc::default(),
        };
        probe.current();
        probe
    }

    fn current(&self) -> ([State; 3], Duration) {
        let mut cache = self.cache.lock().unwrap();
        let now = Instant::now();
        let stale = cache
            .entries
            .map(|(_, until)| until.is_none_or(|time| time <= now));
        if !cache.pending && stale.contains(&true) {
            cache.pending = queue()
                .try_send(Job {
                    path: self.path.clone(),
                    cache: Arc::downgrade(&self.cache),
                    deadline: now + BUDGET,
                    stale,
                })
                .is_ok();
        }
        let states = std::array::from_fn(|i| {
            if stale[i] {
                State::Unknown
            } else {
                cache.entries[i].0
            }
        });
        let valid = cache
            .entries
            .iter()
            .map(|(_, until)| until.unwrap_or(now).saturating_duration_since(now))
            .min()
            .unwrap_or_default();
        (states, valid)
    }

    pub fn snapshot(&self, mode: crate::PermissionMode) -> (SearchSnapshot, Duration) {
        let ([rg, git, grep], ttl) = self.current();
        (
            SearchSnapshot {
                rg,
                git,
                grep,
                mode,
            },
            ttl,
        )
    }

    /// Only on a background executor. A slow lookup falls back to unknown.
    pub fn wait_for_snapshot(&self, mode: crate::PermissionMode) -> (SearchSnapshot, Duration) {
        let start = Instant::now();
        loop {
            let result = self.snapshot(mode);
            if !result.1.is_zero() || start.elapsed() >= Duration::from_millis(55) {
                return result;
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// Invalidate the whole generation. In-flight jobs hold only a weak
    /// reference to the old cache, and cannot overwrite a later result.
    pub fn invalidate(&mut self) {
        self.cache = Arc::default();
        self.current();
    }

    /// Private RPC payload. Never forward the correlation key into a prompt.
    pub fn local_search(&mut self, refresh: bool) -> serde_json::Value {
        if refresh {
            self.cache = Arc::default();
        }
        let ([rg, git, grep], valid) = self.current();
        serde_json::json!({
            "valid_ms": valid.as_millis() as u64,
            "bundled_rg": self.path.bundled.as_ref().filter(|_| rg == State::Bundled).map(|b| &b.digest),
            "fingerprint": self.fingerprint, "os": std::env::consts::OS,
            "tools": { "rg": rg, "git": git, "grep": grep }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup() -> (tempfile::TempDir, SearchPath, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("项目 A");
        let bin = temp.path().join("工具 bin");
        fs::create_dir(&cwd).unwrap();
        fs::create_dir(&bin).unwrap();
        let path = SearchPath {
            bundled: None,
            cwd,
            path: bin.clone().into(),
            windows: false,
            extensions: None,
        };
        (temp, path, bin)
    }

    fn program(path: &Path) {
        fs::write(path, "#!/bin/sh\ntouch executed\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn rg(path: &SearchPath) -> State {
        path.lookup("rg", Instant::now() + Duration::from_secs(2))
    }

    #[test]
    fn search_order_preserves_shadowing_and_never_executes_a_candidate() {
        let (temp, mut path, bin) = setup();
        assert_eq!(rg(&path), State::NotFound);
        program(&bin.join("rg"));
        assert_eq!(rg(&path), State::Candidate);
        let app = temp.path().join("Editor.app");
        fs::create_dir(&app).unwrap();
        program(&app.join("rg"));
        program(&path.cwd.join("rg"));
        for first in [
            Path::new(""),
            Path::new("./bin"),
            &path.cwd,
            &app,
            Path::new("//server/share"),
        ] {
            path.path = std::env::join_paths([first, &bin]).unwrap();
            assert_eq!(rg(&path), State::Unknown, "{first:?}");
        }
        path.path = std::env::join_paths([&bin, &app]).unwrap();
        assert_eq!(rg(&path), State::Candidate);
        assert!(!path.cwd.join("executed").exists());
        assert!(!bin.join("executed").exists());
    }

    #[cfg(unix)]
    #[test]
    fn broken_links_local_aliases_and_missing_execute_bits_are_ambiguous() {
        let (_temp, path, bin) = setup();
        let file = bin.join("rg");
        std::os::unix::fs::symlink(path.cwd.join("rg"), &file).unwrap();
        assert_eq!(rg(&path), State::Unknown);
        program(&path.cwd.join("rg"));
        assert_eq!(rg(&path), State::Unknown);
        fs::remove_file(&file).unwrap();
        fs::write(&file, "no").unwrap();
        assert_eq!(rg(&path), State::Unknown);
        fs::remove_file(&file).unwrap();
        program(&bin.join("real"));
        std::os::unix::fs::symlink(bin.join("real"), &file).unwrap();
        assert_eq!(rg(&path), State::Candidate);
    }

    #[test]
    fn windows_suffix_and_cwd_policy_on_fixture_files() {
        let (_temp, mut path, bin) = setup();
        path.windows = true;
        program(&bin.join("rg.exe"));
        assert_eq!(rg(&path), State::Unknown);
        path.extensions = Some(".COM;.CMD;.eXe;.BAT".into());
        assert_eq!(rg(&path), State::Candidate);
        for name in ["rg.ps1", "rg.cmd", "rg.com", "rg"] {
            program(&bin.join(name));
            assert_eq!(rg(&path), State::Unknown);
            fs::remove_file(bin.join(name)).unwrap();
        }
        program(&path.cwd.join("rg.bat"));
        assert_eq!(rg(&path), State::Unknown);
        assert!(private(Path::new("wINdowsapps/rg.exe")));
        assert!(unsafe_dir(Path::new(r"\\server\bin")));
    }

    #[test]
    fn final_command_overrides_are_scoped_and_do_not_escape_the_private_exchange() {
        let (_temp, path, bin) = setup();
        let mut command = Command::new("unused");
        command
            .current_dir(&path.cwd)
            .env("PATH", "wrong")
            .env("SECRET", "never expose");
        command.env(if cfg!(windows) { "Path" } else { "PATH" }, &bin);
        let mut probe = SearchProbe::new(&command);
        assert_eq!(probe.path.path, bin.as_os_str());
        let original = probe.fingerprint.clone();
        command.env("PATH", "another");
        assert_ne!(original, SearchPath::from_command(&command).fingerprint());
        let wire = probe.local_search(false).to_string();
        assert!(!wire.contains("never expose") && !wire.contains("工具") && !wire.contains("项目"));
        let prior = probe.cache.clone();
        assert_eq!(probe.local_search(true)["tools"]["rg"], "unknown");
        assert!(!Arc::ptr_eq(&probe.cache, &prior));
    }

    #[test]
    fn expiry_and_late_workers_never_publish_old_hints() {
        let (_temp, path, bin) = setup();
        program(&bin.join("rg"));
        let cache = Arc::new(Mutex::new(Cache::default()));
        let job = |deadline| Job {
            path: Arc::new(SearchPath {
                bundled: None,
                cwd: path.cwd.clone(),
                path: path.path.clone(),
                windows: false,
                extensions: None,
            }),
            cache: Arc::downgrade(&cache),
            deadline,
            stale: [true; 3],
        };
        job(Instant::now()).run();
        assert_eq!(cache.lock().unwrap().entries[0].0, State::Unknown);
        job(Instant::now() + Duration::from_secs(2)).run();
        let [(rg, yes), (git, no), _] = cache.lock().unwrap().entries;
        assert_eq!((rg, git), (State::Candidate, State::NotFound));
        assert_eq!(yes.unwrap() - no.unwrap(), LONG - SHORT);
        let probe = SearchProbe {
            cache: cache.clone(),
            path: Arc::new(path),
            fingerprint: String::new(),
        };
        cache.lock().unwrap().entries[0].1 = Some(Instant::now());
        assert_eq!(
            probe.current().0,
            [State::Unknown, State::NotFound, State::NotFound]
        );
    }
}
