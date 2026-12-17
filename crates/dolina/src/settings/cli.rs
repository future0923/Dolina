//! Install instructions are copy-only. Update plans are derived from the detected
//! executable, never from plugin metadata or user-editable command strings.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod pi_bundle;

use super::AgentKind;
use semver::Version;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Platform {
    Mac,
    Windows,
    Linux,
}
impl Platform {
    pub const ALL: [Self; 3] = [Self::Mac, Self::Windows, Self::Linux];
    pub fn label(self) -> &'static str {
        match self {
            Self::Mac => "macOS",
            Self::Windows => "Windows",
            Self::Linux => "Linux",
        }
    }
    pub fn host() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }
}

pub(super) fn commands(agent: AgentKind, os: Platform) -> Vec<(&'static str, String)> {
    use AgentKind::*;
    use Platform::*;
    let mut ways = Vec::new();
    match (agent, os) {
        (Claude, Windows) => ways.push(("PowerShell", "irm https://claude.ai/install.ps1 | iex".into())),
        (Claude, _) => ways.push(("安装脚本", "curl -fsSL https://claude.ai/install.sh | bash".into())),
        (Codex, Windows) => ways.push(("PowerShell", "irm https://chatgpt.com/codex/install.ps1 | iex".into())),
        (Codex, _) => {
            ways.push(("安装脚本", "curl -fsSL https://chatgpt.com/codex/install.sh | sh".into()));
            if os == Mac {
                ways.push(("Homebrew", "brew install --cask codex".into()));
            }
        }
        (OpenCode, Mac | Linux) => ways.push(("安装脚本", "curl -fsSL https://opencode.ai/v2/install | bash".into())),
        (Gemini, Mac | Linux) => ways.push(("Homebrew", "brew install gemini-cli".into())),
        _ => {}
    }
    if let Some(cmd) = agent.setup().install {
        ways.push(("npm", if os == Windows { cmd.replacen("npm ", "npm.cmd ", 1) } else { cmd.to_owned() }));
    }
    ways
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    Native,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    PiBundle(pi_bundle::Bundle),
    Brew(&'static str, bool),
    Npm(PathBuf),
    Pnpm,
    Bun,
    Yarn,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Install {
    binary: PathBuf,
    real: PathBuf,
    tool: PathBuf,
    source: Source,
    package: &'static str,
}
#[derive(Clone, Debug)]
pub(super) struct Update {
    pub agent: AgentKind,
    pub target: Version,
    before: Version,
    install: Install,
}

fn version(text: &str) -> Option<Version> {
    Version::parse(text.trim().trim_start_matches('v')).ok()
}
fn tool(name: &str) -> Option<PathBuf> {
    agent_core::locate_command(name).filter(|p| p.is_absolute())
}
fn shim(path: &Path) -> String {
    if fs::metadata(path).is_ok_and(|m| m.len() <= 64 * 1024) {
        fs::read_to_string(path).unwrap_or_default().replace('\\', "/")
    } else {
        String::new()
    }
}

impl Install {
    fn detect(agent: AgentKind, binary: &Path, installed: &Version) -> Option<Self> {
        use AgentKind::*;
        let real = binary.canonicalize().ok()?;
        let path = real.to_str()?.replace('\\', "/");
        let mut package = match agent {
            Pi => "@earendil-works/pi-coding-agent",
            Codex => "@openai/codex",
            Claude => "@anthropic-ai/claude-code",
            OpenCode => "@opencode/cli",
            Gemini => "@google/gemini-cli",
            Plugin(_) => return None,
        };
        if agent == OpenCode && installed.major < 2 {
            package = "opencode-ai";
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let standalone = (agent == Pi)
            .then(|| pi_bundle::Bundle::detect(binary, &real, installed, package))
            .flatten().map(Source::PiBundle);
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let standalone: Option<Source> = None;
        let source = if let Some((_, tail)) = path.rsplit_once("/Cellar/").or_else(|| path.rsplit_once("/Caskroom/")) {
            let name = match (agent, tail.split('/').next()?) {
                (Claude, "claude-code") => "claude-code",
                (Claude, "claude-code@latest") => "claude-code@latest",
                (Codex, "codex") => "codex",
                (Gemini, "gemini-cli") => "gemini-cli",
                (OpenCode, "opencode") => "opencode",
                (OpenCode, "opencode-v2") => "opencode-v2",
                (Pi, "pi-coding-agent") => "pi-coding-agent",
                _ => return None,
            };
            Source::Brew(name, path.contains("/Caskroom/"))
        } else if match agent {
            Codex => path.contains("/.codex/packages/standalone/"),
            Claude => path.contains("/.local/share/claude/versions/") || path.ends_with("/.local/bin/claude.exe"),
            OpenCode => path.ends_with("/.opencode/bin/opencode") || path.ends_with("/.opencode/bin/opencode.exe"),
            _ => false,
        } {
            Source::Native
        } else if let Some(bundle) = standalone {
            bundle
        } else {
            let wrapper = shim(&real);
            if agent == Pi && (path.contains("/node_modules/@mariozechner/pi-coding-agent/")
                || wrapper.contains("/node_modules/@mariozechner/pi-coding-agent/"))
            {
                package = "@mariozechner/pi-coding-agent";
            }
            let suffix = format!("/node_modules/{package}/");
            if (path.contains("/pnpm/global/") || wrapper.contains("/pnpm/global/"))
                && (path.contains(&suffix) || wrapper.contains(&suffix))
            {
                Source::Pnpm
            } else if path.contains("/.bun/install/global/") && path.contains(&suffix) {
                Source::Bun
            } else if path.contains("/yarn/global/") && path.contains(&suffix) {
                Source::Yarn
            } else if let Some((root, _)) = path.rsplit_once(&format!("/lib{suffix}")) {
                // Only a global prefix's own bin, never a project's node_modules/.bin.
                let prefix = PathBuf::from(root);
                if !prefix.is_absolute() || binary.parent()?.canonicalize().ok()? != prefix.join("bin") {
                    return None;
                }
                Source::Npm(prefix)
            } else if cfg!(windows)
                && wrapper.contains(&suffix)
                && binary.parent()?.join("node_modules").join(package).join("package.json").is_file()
            {
                Source::Npm(binary.parent()?.to_owned())
            } else {
                return None;
            }
        };
        let tool = match &source {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Source::PiBundle(_) => binary.to_owned(),
            Source::Native => binary.to_owned(),
            Source::Brew(_, _) => tool("brew")?,
            Source::Npm(prefix) => {
                let local = if cfg!(windows) { prefix.join("npm.cmd") } else { prefix.join("bin/npm") };
                if agent_core::executable(&local) { local } else { tool("npm")? }
            }
            Source::Pnpm => tool("pnpm")?,
            Source::Bun => tool("bun")?,
            Source::Yarn => tool("yarn")?,
        };
        Some(Self { binary: binary.to_owned(), real, tool, source, package })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.tool);
        // Do not read a project's package-manager config or run in its directory.
        cmd.current_dir(dirs::home_dir().unwrap_or_else(std::env::temp_dir))
            .env("PATH", agent_core::agent_path())
            .env("CI", "1")
            .env("HOMEBREW_NO_INSTALL_CLEANUP", "1");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd
    }
    fn latest(&self) -> Option<Version> {
        let read =
            |cmd: &mut Command| agent_core::probe_stdout_bounded(cmd, Duration::from_secs(12), &[0], 512 * 1024).ok();
        let mut cmd = self.command();
        match self.source {
            Source::Brew(name, cask) => {
                let text = read(cmd.args(["info", "--json=v2", if cask { "--cask" } else { "--formula" }, name]))?;
                let info: serde_json::Value = serde_json::from_str(&text).ok()?;
                version(info.pointer(if cask { "/casks/0/version" } else { "/formulae/0/versions/stable" })?.as_str()?)
            }
            Source::Npm(_) | Source::Pnpm => {
                let text = read(cmd.args(["view", self.package, "dist-tags.latest", "--json"]))?;
                version(&serde_json::from_str::<String>(&text).ok()?)
            }
            _ => release_version(&format!("https://registry.npmjs.org/{}/latest", self.package.replace('/', "%2f"))),
        }
    }
}

fn release_version(url: &str) -> Option<Version> {
    use std::io::Read;
    #[derive(serde::Deserialize)]
    struct Release {
        version: String,
    }
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?;
    version(&serde_json::from_reader::<_, Release>(response.take(1024 * 1024)).ok()?.version)
}

pub(super) const PI_DOWNLOAD: &str = "https://github.com/earendil-works/pi/releases/latest";

#[derive(Clone, Debug)]
pub(super) enum Check {
    Available(Update),
    PiDownload(Version),
    Current,
    External,
    Failed,
}

fn latest_pi_release(mut lookup: impl FnMut(&str) -> Option<Version>) -> Option<Version> {
    // The npm metadata is only a fallback for the release number. The actual
    // download still has to match the tagged binary and checksum on GitHub.
    lookup("https://pi.dev/api/latest-version")
        .or_else(|| lookup("https://registry.npmjs.org/@earendil-works%2fpi-coding-agent/latest"))
}

impl Update {
    pub fn check(agent: AgentKind, binary: &Path, current: &str) -> Check {
        Self::check_with(agent, binary, current, || latest_pi_release(release_version))
    }

    fn check_with(
        agent: AgentKind,
        binary: &Path,
        current: &str,
        pi_latest: impl FnOnce() -> Option<Version>,
    ) -> Check {
        let Some(before) = version(current) else { return Check::Failed };
        let install = Install::detect(agent, binary, &before);
        let latest = match &install {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Some(Install { source: Source::PiBundle(_), .. }) => pi_latest(),
            Some(install) => install.latest(),
            // Unknown wrappers and embedded copies must never be replaced.
            None if agent == AgentKind::Pi && binary.is_file() => pi_latest(),
            None => return Check::External,
        };
        let Some(target) = latest else { return Check::Failed };
        if !target.pre.is_empty() {
            return Check::Failed;
        }
        if target.cmp_precedence(&before).is_le() {
            return Check::Current;
        }
        // OpenCode 1's installer cannot switch to the 2.x package supported by this host.
        if agent == AgentKind::OpenCode && agent_acp::version_too_old(&target.to_string()) {
            return Check::External;
        }
        match install {
            Some(install) => Check::Available(Self { agent, install, before, target }),
            None => Check::PiDownload(target),
        }
    }
    fn command(&self) -> Command {
        let mut cmd = self.install.command();
        let package = self.install.package;
        let spec = format!("{package}@{}", self.target);
        let scripts = matches!(self.agent, AgentKind::Claude | AgentKind::OpenCode);
        match &self.install.source {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Source::PiBundle(_) => unreachable!("standalone Pi has no self-update command"),
            Source::Native if self.agent == AgentKind::OpenCode => {
                cmd.arg("upgrade").arg(self.target.to_string());
            }
            Source::Native => {
                cmd.arg("update");
            }
            Source::Brew(name, cask) => {
                cmd.args(["upgrade", if *cask { "--cask" } else { "--formula" }, name]);
            }
            Source::Npm(prefix) => {
                cmd.args(["install", "-g", "--prefix"]).arg(prefix);
                if scripts {
                    cmd.arg(format!("--allow-scripts={package}"));
                }
                if self.agent == AgentKind::Pi {
                    cmd.arg("--ignore-scripts");
                }
                cmd.arg(spec);
            }
            Source::Pnpm => {
                cmd.args(["add", "-g"]);
                if scripts {
                    cmd.arg(format!("--allow-build={package}"));
                }
                cmd.arg(spec);
            }
            Source::Bun => {
                cmd.args(["add", "-g"]);
                if scripts {
                    cmd.arg("--trust");
                }
                cmd.arg(spec);
            }
            Source::Yarn => {
                cmd.args(["global", "add", &spec]);
            }
        }
        cmd
    }
    pub fn run(&self) -> Result<(), String> {
        self.run_at(self.agent.adapter().locate().as_deref())
    }
    fn run_at(&self, located: Option<&Path>) -> Result<(), String> {
        let bin = &self.install.binary;
        let current = agent_core::version(bin).ok().and_then(|s| version(&s));
        if current.as_ref() != Some(&self.before)
            || located != Some(bin.as_path())
            || Install::detect(self.agent, bin, &self.before).as_ref() != Some(&self.install)
        {
            return Err("安装已变化，请重新检测".into());
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Source::PiBundle(bundle) = &self.install.source {
            return bundle.update(self);
        }
        let mut cmd = self.command();
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child =
            agent_core::spawn_with_child_signal_delivery(&mut cmd).map_err(|e| format!("无法启动更新，{e}"))?;
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                if !status.success() {
                    return Err(format!("更新失败，退出码 {}", status.code().unwrap_or(-1)));
                }
                break;
            }
            if start.elapsed() >= Duration::from_secs(300) {
                #[cfg(unix)]
                if let Some(id) = rustix::process::Pid::from_raw(child.id() as i32) {
                    let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err("更新超时".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let after = agent_core::version(bin).ok().and_then(|s| version(&s)).ok_or("更新后无法读取版本")?;
        if after.cmp_precedence(&self.target).is_lt() {
            return Err(format!("更新后仍为 {after}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn install_instructions_follow_the_selected_platform() {
        for agent in AgentKind::BUILTIN {
            for os in Platform::ALL {
                let ways = commands(agent, os);
                let npm = &ways.iter().find(|(via, _)| *via == "npm").unwrap().1;
                assert_eq!(npm.starts_with("npm.cmd "), os == Platform::Windows);
                assert!(ways.iter().all(|(_, cmd)| !cmd.contains('\n')));
                assert!(
                    !ways.iter().any(|(via, _)| os == Platform::Windows && matches!(*via, "安装脚本" | "Homebrew"))
                );
            }
        }
        assert_eq!(commands(AgentKind::Claude, Platform::Windows)[0].0, "PowerShell");
        assert_eq!(commands(AgentKind::Claude, Platform::Mac)[0].0, "安装脚本");
        assert_eq!(commands(AgentKind::Codex, Platform::Linux).len(), 2);
    }

    #[test]
    fn unknown_or_embedded_binaries_are_not_updated() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("ChatGPT.app/Contents/Resources/codex");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "").unwrap();
        assert!(Install::detect(AgentKind::Codex, &bin, &Version::new(1, 0, 0)).is_none());
        assert!(version("1.2.3; echo not-a-version").is_none());
        assert_eq!(version("v1.7.0"), Some(Version::new(1, 7, 0)));
    }

    #[test]
    fn standalone_pi_retries_metadata_without_changing_install_source() {
        let mut requests = Vec::new();
        let result = latest_pi_release(|url| {
            requests.push(url.to_owned());
            url.contains("registry.npmjs.org").then(|| Version::new(1, 10, 0))
        });
        assert_eq!(result, version("1.10.0"));
        assert_eq!(requests.len(), 2);
        assert_eq!(latest_pi_release(|_| None), None);
    }

    #[test]
    fn unrecognized_pi_checks_releases_without_planning_a_global_install() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("pi-1.7.0/pi");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "").unwrap();
        #[cfg(unix)]
        let bin = {
            let link = dir.path().join("pi");
            std::os::unix::fs::symlink(&bin, &link).unwrap();
            link
        };
        let check = |latest| Update::check_with(AgentKind::Pi, &bin, "1.7.0", || latest);
        assert!(matches!(check(version("1.10.0")), Check::PiDownload(v) if v == Version::new(1,10,0)));
        assert!(matches!(check(version("1.7.0")), Check::Current));
        assert!(matches!(check(None), Check::Failed));
        assert!(matches!(check(version("1.8.0-beta")), Check::Failed));
        assert!(matches!(Update::check_with(AgentKind::Codex, &bin, "1.7.0", || unreachable!()), Check::External));
    }

    #[test]
    fn standalone_updates_follow_the_original_channel() {
        let dir = tempfile::tempdir().unwrap();
        for (agent, relative, verb) in [
            (AgentKind::Codex, ".codex/packages/standalone/releases/1/bin/codex", "update"),
            (AgentKind::Claude, ".local/share/claude/versions/1.0.0", "update"),
            (AgentKind::OpenCode, ".opencode/bin/opencode", "upgrade"),
        ] {
            let bin = dir.path().join(relative);
            fs::create_dir_all(bin.parent().unwrap()).unwrap();
            fs::write(&bin, "").unwrap();
            let before = Version::new(1, 0, 0);
            let install = Install::detect(agent, &bin, &before).unwrap();
            assert_eq!(install.source, Source::Native);
            if agent == AgentKind::OpenCode {
                assert_eq!(install.package, "opencode-ai");
            }
            let job = Update { agent, before, target: Version::new(1, 1, 0), install };
            let cmd = job.command();
            assert_eq!(cmd.get_program(), bin);
            assert_eq!(cmd.get_args().next().unwrap(), verb);
        }
    }

    #[cfg(unix)]
    #[test]
    fn managed_pi_keeps_its_package_and_global_prefix() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bin = root.join("bin/pi");
        let npm = root.join("bin/npm");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&npm, "#!/bin/sh\necho '\"1.10.0\"'\n").unwrap();
        fs::set_permissions(&npm, fs::Permissions::from_mode(0o755)).unwrap();
        for package in ["@earendil-works/pi-coding-agent", "@mariozechner/pi-coding-agent"] {
            let script = root.join("lib/node_modules").join(package).join("dist/bundle/cli.js");
            fs::create_dir_all(script.parent().unwrap()).unwrap();
            fs::write(&script, "").unwrap();
            symlink(&script, &bin).unwrap();
            let check = Update::check_with(AgentKind::Pi, &bin, "1.7.0", || panic!("unexpected standalone lookup"));
            let Check::Available(job) = check else { panic!("expected npm update") };
            let cmd = job.command();
            assert_eq!(cmd.get_program(), npm);
            let args = cmd.get_args().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>();
            assert_eq!(args, ["install", "-g", "--prefix", root.to_str().unwrap(), "--ignore-scripts",
                &format!("{package}@1.10.0")]);
            fs::remove_file(&bin).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn global_update_is_explicit_pinned_and_verified() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bin = root.join("bin/codex");
        let npm = root.join("bin/npm");
        let target = root.join("lib/node_modules/@openai/codex/bin/codex");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        let script = |p: &Path, body: &str| {
            fs::write(p, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        };
        symlink(&target, &bin).unwrap();
        script(&target, r#"cat "$(dirname "$0")/version""#);
        fs::write(root.join("bin/version"), "0.8.0").unwrap();
        script(
            &npm,
            r#"
            cd "$(dirname "$0")" || exit 2
            if [ "$1" = view ]; then cat latest; exit; fi
            echo "$@" >> calls
            if [ -f fail ]; then exit 8; fi
            if [ -f change ]; then echo 0.10.0 > version; fi"#,
        );
        let check = || Update::check(AgentKind::Codex, &bin, "0.8.0");
        for latest in ["0.7.0", "0.8.0", "0.9.0-rc.1", "invalid"] {
            fs::write(root.join("bin/latest"), format!("\"{latest}\"")).unwrap();
            assert!(matches!(check(), Check::Current | Check::Failed));
        }
        fs::write(root.join("bin/latest"), "\"0.10.0\"").unwrap();
        let Check::Available(job) = check() else { panic!("expected an update") };
        assert!(job.run_at(Some(&target)).is_err());
        assert!(!root.join("bin/calls").exists());
        fs::write(root.join("bin/fail"), "").unwrap();
        assert!(job.run_at(Some(&bin)).unwrap_err().contains('8'));
        fs::remove_file(root.join("bin/fail")).unwrap();
        assert!(job.run_at(Some(&bin)).unwrap_err().contains("0.8.0"));
        fs::write(root.join("bin/change"), "").unwrap();
        job.run_at(Some(&bin)).unwrap();
        assert!(job.run_at(Some(&bin)).is_err());
        let calls = fs::read_to_string(root.join("bin/calls")).unwrap();
        assert_eq!(calls.lines().count(), 3);
        assert!(
            calls.lines().all(|line| line == format!("install -g --prefix {} @openai/codex@0.10.0", root.display()))
        );
    }
}
