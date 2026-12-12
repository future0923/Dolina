//! P-11: Worker processes run inside a system sandbox. On macOS that is
//! `sandbox-exec` with a deny-by-default profile: system libraries, Node and the
//! package snapshot are readable, only the plugin's data directory and a
//! private temporary directory are writable, and network or system programs
//! are allowed only when the plugin holds that permission. Linux (Landlock and
//! seccomp) and Windows (AppContainer and a job object) get the same rules
//! from `peregrine_sandbox`, through this app relaunched as its helper.

use std::path::{Path, PathBuf};

use agent_core::Spawn;

use crate::extensions::{self, Result};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// What a Worker may reach beyond its own files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Policy {
    pub network: bool,
    pub process: bool,
}

/// Whether Workers on this platform are isolated.
pub(crate) const fn supported() -> bool {
    cfg!(target_os = "macos") || peregrine_sandbox::supported()
}

/// The label a Worker card carries.
pub(crate) const fn label() -> &'static str {
    if supported() { "沙箱运行" } else { "可信插件 · 本平台未隔离" }
}

/// A started sandbox keeps its temporary directory alive with the process.
pub(crate) struct Jail {
    pub spawn: Spawn,
    pub _temp: Option<tempfile::TempDir>,
}

/// The real path of `path`, resolving symlinks in the part that exists.
/// Profiles match real paths only: `/var/folders` is `/private/var/folders`.
fn real(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else { break };
        rest.push(name.to_owned());
        if !existing.pop() { break; }
    }
    let mut resolved = existing.canonicalize().unwrap_or(existing);
    resolved.extend(rest.into_iter().rev());
    plain(resolved)
}

/// Windows canonical paths start with `\\?\`, which Node's module loader
/// does not expect; drive-letter paths work without it.
fn plain(path: PathBuf) -> PathBuf {
    if cfg!(windows) && let Some(rest) = path.to_str().and_then(|text| text.strip_prefix(r"\\?\"))
        && rest.as_bytes().get(1) == Some(&b':') {
        return PathBuf::from(rest);
    }
    path
}

pub(crate) fn profile(policy: Policy) -> String {
    let mut profile = String::from(concat!(
        "(version 1)\n",
        "(deny default)\n",
        "(allow process-fork)\n",
        "(allow process-exec (literal (param \"NODE\")))\n",
        "(allow file-read*\n",
        "  (subpath \"/usr/lib\") (subpath \"/usr/share\") (subpath \"/System\") (subpath \"/Library/Apple\")\n",
        "  (subpath \"/private/var/db/dyld\") (subpath \"/private/var/db/timezone\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\")\n",
        "  (literal \"/dev/null\") (literal \"/dev/urandom\") (literal \"/dev/random\")\n",
        "  (subpath (param \"NODE_PREFIX\")) (subpath (param \"PACKAGE\")) (subpath (param \"DATA\")) (subpath (param \"TEMP\"))\n",
        "  (literal \"/\") (literal \"/private\") (literal \"/private/var\") (subpath \"/private/etc\") (literal \"/etc\") (literal \"/var\") (literal \"/tmp\"))\n",
        "(allow file-read-metadata)\n",
        "(allow file-write* (subpath (param \"DATA\")) (subpath (param \"TEMP\")) (literal \"/dev/null\"))\n",
        "(allow sysctl-read)\n",
        "(allow mach-lookup (global-name \"com.apple.system.opendirectoryd.libinfo\") (global-name \"com.apple.system.notification_center\"))\n",
        "(allow ipc-posix-shm-read-data)\n",
    ));
    if policy.network {
        profile.push_str(concat!(
            "(allow network-outbound)\n",
            "(allow system-socket)\n",
            "(allow mach-lookup (global-name \"com.apple.dnssd.service\") (global-name \"com.apple.SystemConfiguration.configd\")",
            " (global-name \"com.apple.SystemConfiguration.DNSConfiguration\") (global-name \"com.apple.trustd.agent\"))\n",
        ));
    }
    if policy.process {
        profile.push_str(concat!(
            "(allow process-exec (subpath \"/usr/bin\") (subpath \"/usr/sbin\") (subpath \"/bin\"))\n",
            "(allow file-read* (subpath \"/usr/bin\") (subpath \"/usr/sbin\") (subpath \"/bin\") (subpath \"/usr/libexec\"))\n",
            "(allow mach-lookup)\n",
            "(allow iokit-open)\n",
        ));
    }
    profile
}

/// The command line that starts `entry` under Node, sandboxed where supported.
/// `data` is the plugin's own directory; it need not exist yet.
pub(crate) fn wrap(node: &Path, entry: &Path, package: &Path, data: &Path, policy: Policy, mut env: Vec<(String, String)>) -> Result<Jail> {
    let entry = entry.to_str().ok_or("Worker 入口不是 UTF-8 路径")?.to_owned();
    if !supported() {
        return Ok(Jail { spawn: Spawn { program: node.into(), args: vec![entry], env, cwd: package.into() }, _temp: None });
    }
    if peregrine_sandbox::supported() {
        return helper(node, Path::new(&entry), package, data, policy, env);
    }
    if !Path::new(SANDBOX_EXEC).is_file() {
        return Err("无法启动沙箱：系统里没有 sandbox-exec".into());
    }
    let temp = tempfile::Builder::new().prefix("peregrine-worker-").tempdir().map_err(|error| format!("无法启动沙箱：{error}"))?;
    let node = real(node);
    let node_prefix = node.parent().and_then(Path::parent).map_or_else(|| node.clone(), Path::to_path_buf);
    let package = real(package);
    let temp_path = real(temp.path());
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| "无法启动沙箱：路径不是 UTF-8".to_owned());
    let mut args = vec!["-p".to_owned(), profile(policy)];
    for (name, path) in [("NODE", &node), ("NODE_PREFIX", &node_prefix), ("PACKAGE", &package), ("DATA", &real(data)), ("TEMP", &temp_path)] {
        args.push("-D".into());
        args.push(format!("{name}={}", text(path)?));
    }
    args.push(text(&node)?);
    args.push(entry);
    env.push(("TMPDIR".into(), format!("{}/", text(&temp_path)?)));
    Ok(Jail { spawn: Spawn { program: SANDBOX_EXEC.into(), args, env, cwd: package }, _temp: Some(temp) })
}

/// Linux and Windows: this app, relaunched as `--plugin-sandbox <rules>`,
/// confines itself (Linux) or a child (Windows) and runs Node.
fn helper(node: &Path, entry: &Path, package: &Path, data: &Path, policy: Policy, mut env: Vec<(String, String)>) -> Result<Jail> {
    peregrine_sandbox::check().map_err(|error| format!("无法启动沙箱：{error}"))?;
    let program = std::env::current_exe().map_err(|error| format!("无法启动沙箱：{error}"))?;
    let temp = tempfile::Builder::new().prefix("peregrine-worker-").tempdir().map_err(|error| format!("无法启动沙箱：{error}"))?;
    let name = data.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let rules = peregrine_sandbox::Rules {
        node: real(node), entry: entry.into(), package: real(package), data: real(data), temp: real(temp.path()),
        network: policy.network, process: policy.process, name,
    };
    let rules = serde_json::to_string(&rules).map_err(|error| format!("无法启动沙箱：{error}"))?;
    let temp_path = real(temp.path()).to_string_lossy().into_owned();
    env.push(("TMPDIR".into(), temp_path.clone()));
    if cfg!(windows) { env.extend([("TEMP".into(), temp_path.clone()), ("TMP".into(), temp_path)]); }
    Ok(Jail { spawn: Spawn { program, args: vec![peregrine_sandbox::FLAG.into(), rules], env, cwd: real(package) }, _temp: Some(temp) })
}

/// Compatibility: Worker API ^1.6 and earlier had no network or process
/// permission, so they keep both; files are confined all the same.
pub(crate) fn policy(api: &str, network: bool, process: bool) -> Policy {
    if crate::plugins::worker::strict_api(api) { Policy { network, process } } else { Policy { network: true, process: true } }
}

pub(crate) fn err(error: impl std::fmt::Display) -> String {
    if supported() { format!("无法启动沙箱：{}", extensions::err(error)) } else { extensions::err(error) }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    const PROBE: &str = r#"
import fs from "node:fs";
import os from "node:os";
import net from "node:net";
import { execFileSync } from "node:child_process";
const out = {};
const attempt = async (name, run) => { try { await run(); out[name] = "ok"; } catch (error) { out[name] = "denied"; } };
const env = JSON.parse(fs.readFileSync(new URL("./env.json", import.meta.url)));
await attempt("readOutside", () => fs.readFileSync(env.secret));
await attempt("writeData", () => { fs.mkdirSync(env.data, { recursive: true }); fs.writeFileSync(env.data + "/state.json", "{}"); });
await attempt("writeTemp", () => fs.writeFileSync(os.tmpdir() + "/scratch", "x"));
await attempt("writeOutside", () => fs.writeFileSync(env.outside, "x"));
await attempt("exec", () => execFileSync("/bin/echo", ["hi"]));
await attempt("connect", () => new Promise((resolve, reject) => {
  const socket = net.connect(env.port, "127.0.0.1", () => { socket.destroy(); resolve(); });
  socket.on("error", reject);
}));
process.stdout.write(JSON.stringify(out));
"#;

    fn run(policy: Policy) -> serde_json::Value {
        let node = crate::plugins::worker::node().expect("node for the sandbox test");
        let package = tempfile::tempdir().unwrap();
        let data_root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let secret = elsewhere.path().join("secret.txt");
        std::fs::write(&secret, "secret").unwrap();
        let data = data_root.path().join("example.plugin");
        std::fs::write(package.path().join("main.mjs"), PROBE).unwrap();
        std::fs::write(package.path().join("env.json"), serde_json::json!({
            "secret": real(&secret), "data": real(&data), "outside": real(&elsewhere.path().join("written")),
            "port": listener.local_addr().unwrap().port(),
        }).to_string()).unwrap();
        let jail = wrap(&node, &package.path().join("main.mjs"), package.path(), &data, policy, vec![]).unwrap();
        assert_eq!(jail.spawn.program, Path::new(SANDBOX_EXEC));
        let output = std::process::Command::new(&jail.spawn.program).args(&jail.spawn.args).current_dir(&jail.spawn.cwd)
            .env_clear().envs(jail.spawn.env.iter().cloned()).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[test]
    fn worker_reads_and_writes_only_its_own_files() {
        let strict = run(Policy::default());
        assert_eq!(strict, serde_json::json!({
            "readOutside": "denied", "writeData": "ok", "writeTemp": "ok", "writeOutside": "denied", "exec": "denied", "connect": "denied",
        }));
        let open = run(Policy { network: true, process: true });
        assert_eq!(open, serde_json::json!({
            "readOutside": "denied", "writeData": "ok", "writeTemp": "ok", "writeOutside": "denied", "exec": "ok", "connect": "ok",
        }));
    }

    #[test]
    fn profile_adds_only_what_is_granted() {
        let strict = profile(Policy::default());
        assert!(strict.starts_with("(version 1)\n(deny default)"));
        assert!(!strict.contains("network-outbound") && !strict.contains("\"/usr/bin\""));
        assert!(profile(Policy { network: true, process: false }).contains("(allow network-outbound)"));
        assert!(profile(Policy { network: false, process: true }).contains("(allow process-exec (subpath \"/usr/bin\")"));
    }

    #[test]
    fn real_paths_resolve_through_missing_tails() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("a/b");
        assert_eq!(real(&missing), temp.path().canonicalize().unwrap().join("a/b"));
        assert!(real(Path::new("/var/folders")).starts_with("/private/var"));
    }
}
