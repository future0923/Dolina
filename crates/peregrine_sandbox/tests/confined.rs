//! The same probe as the macOS sandbox test, through the real helper and a
//! real Node: needs `node` (20+) on PATH. No model calls.
#![cfg(any(target_os = "linux", windows))]

use std::path::{Path, PathBuf};
use std::process::Command;

use peregrine_sandbox::{FLAG, Rules};
use serde_json::{Value, json};

const PROBE: &str = r#"
import fs from "node:fs";
import os from "node:os";
import net from "node:net";
import path from "node:path";
import { execFileSync } from "node:child_process";
const out = {};
const attempt = async (name, run) => { try { await run(); out[name] = "ok"; } catch (error) { out[name] = "denied"; } };
const env = JSON.parse(fs.readFileSync(new URL("./env.json", import.meta.url)));
await attempt("readOutside", () => fs.readFileSync(env.secret));
await attempt("writePackage", () => fs.writeFileSync(new URL("./changed", import.meta.url), "x"));
await attempt("writeData", () => { fs.mkdirSync(env.data, { recursive: true }); fs.writeFileSync(path.join(env.data, "state.json"), "{}"); });
await attempt("writeTemp", () => fs.writeFileSync(path.join(os.tmpdir(), "scratch"), "x"));
await attempt("writeOutside", () => fs.writeFileSync(env.outside, "x"));
await attempt("exec", () => execFileSync(env.program, env.args));
await attempt("execData", () => {
  const copy = path.join(env.data, path.basename(env.program));
  fs.copyFileSync(env.program, copy);
  fs.chmodSync(copy, 0o755);
  execFileSync(copy, env.args);
});
await attempt("connect", () => new Promise((resolve, reject) => {
  const socket = net.connect(env.port, env.host, () => { socket.destroy(); resolve(); });
  socket.setTimeout(5000, () => socket.destroy(new Error("timeout")));
  socket.on("error", reject);
}));
out.tmpdir = os.tmpdir();
out.executable = process.execPath;
process.stdout.write(JSON.stringify(out));
"#;

fn helper() -> Command {
    let built = Path::new(env!("CARGO_BIN_EXE_peregrine-sandbox-test"));
    #[cfg(windows)]
    if !built.is_absolute() {
        return Command::new(std::env::current_exe().unwrap().with_file_name("peregrine-sandbox-test.exe"));
    }
    Command::new(built)
}

fn node() -> PathBuf {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|dir| dir.join(name))
        .find(|path| path.is_file()).expect("node on PATH").canonicalize().unwrap()
}

fn plain(path: &Path) -> PathBuf {
    let path = path.canonicalize().unwrap();
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text).to_string())
}

fn run(network: bool, process: bool) -> Value {
    let package = tempfile::tempdir().unwrap();
    let data_root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    #[cfg(not(windows))]
    let endpoint = listener.local_addr().unwrap();
    #[cfg(windows)]
    let endpoint = match std::env::var("PEREGRINE_SANDBOX_TEST_TCP") {
        Ok(value) => {
            let address: std::net::SocketAddr = value.parse().expect("test server IP:port");
            assert!(!address.ip().is_loopback() && !address.ip().is_unspecified());
            address
        }
        Err(_) if !network => listener.local_addr().unwrap(),
        Err(_) => panic!("set PEREGRINE_SANDBOX_TEST_TCP to a reachable non-loopback IP:port"),
    };
    let secret = elsewhere.path().join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();
    let data = plain(data_root.path()).join("example.plugin");
    let (program, args) = if cfg!(windows) {
        (std::env::var("SystemRoot").unwrap() + r"\System32\whoami.exe", vec![])
    } else {
        ("/bin/echo".to_owned(), vec!["hi".to_owned()])
    };
    std::fs::write(package.path().join("main.mjs"), PROBE).unwrap();
    std::fs::write(package.path().join("env.json"), json!({
        "secret": plain(&secret), "data": data, "outside": plain(elsewhere.path()).join("written"),
        "host": endpoint.ip().to_string(), "port": endpoint.port(), "program": program, "args": args,
    }).to_string()).unwrap();
    let rules = Rules {
        node: node(), entry: plain(package.path()).join("main.mjs"), package: plain(package.path()), data,
        temp: plain(temp.path()), network, process, name: "example.plugin".into(),
    };
    peregrine_sandbox::check().expect("this machine can sandbox");
    let output = helper()
        .args([FLAG, &serde_json::to_string(&rules).unwrap()])
        .current_dir(&rules.package).output().unwrap();
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Isolation::DeleteAppContainerProfile;
        let name: Vec<_> = peregrine_sandbox::container_name(&rules).encode_utf16().chain(Some(0)).collect();
        let status = unsafe { DeleteAppContainerProfile(name.as_ptr()) };
        assert!(status >= 0 || !output.status.success(), "removing test AppContainer failed: {status:#x}");
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let mut result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let tmpdir = result.as_object_mut().unwrap().remove("tmpdir").unwrap();
    let executable = result.as_object_mut().unwrap().remove("executable").unwrap();
    let scratch = if cfg!(windows) { rules.temp.join("scratch") } else { rules.temp.clone() };
    let runtime = if cfg!(windows) { rules.temp.join("node.exe") } else { rules.node.clone() };
    assert_eq!(plain(Path::new(tmpdir.as_str().unwrap())), scratch);
    assert_eq!(plain(Path::new(executable.as_str().unwrap())), runtime);
    assert_eq!(result.as_object_mut().unwrap().remove("writePackage"), Some(json!("denied")));
    assert!(!package.path().join("changed").exists());
    assert!(!elsewhere.path().join("written").exists());
    result
}

#[test]
fn worker_reads_and_writes_only_its_own_files() {
    assert_eq!(run(false, false), json!({
        "readOutside": "denied", "writeData": "ok", "writeTemp": "ok", "writeOutside": "denied",
        "exec": "denied", "execData": "denied", "connect": "denied",
    }));
}

#[test]
#[cfg_attr(windows, ignore = "requires a reachable non-loopback PEREGRINE_SANDBOX_TEST_TCP")]
fn granted_network_and_programs_are_allowed_but_files_stay_confined() {
    assert_eq!(run(true, true), json!({
        "readOutside": "denied", "writeData": "ok", "writeTemp": "ok", "writeOutside": "denied",
        "exec": "ok", "execData": if cfg!(windows) { "ok" } else { "denied" }, "connect": "ok",
    }));
}

#[test]
#[cfg_attr(windows, ignore = "requires a reachable non-loopback PEREGRINE_SANDBOX_TEST_TCP")]
fn network_permission_does_not_grant_program_or_file_access() {
    assert_eq!(run(true, false), json!({
        "readOutside": "denied", "writeData": "ok", "writeTemp": "ok", "writeOutside": "denied",
        "exec": "denied", "execData": "denied", "connect": "ok",
    }));
}

#[test]
fn program_permission_does_not_grant_network_or_file_access() {
    assert_eq!(run(false, true), json!({
        "readOutside": "denied", "writeData": "ok", "writeTemp": "ok", "writeOutside": "denied",
        "exec": "ok", "execData": if cfg!(windows) { "ok" } else { "denied" }, "connect": "denied",
    }));
}

#[test]
fn bad_rules_fail_closed_without_running_anything() {
    let output = helper().args([FLAG, "{"]).output().unwrap();
    assert_eq!(output.status.code(), Some(121));
    assert!(String::from_utf8_lossy(&output.stderr).contains("无法启动沙箱"));
}
