//! Explicit network smoke test. Every install uses a fresh temporary catalogue.
//! Never use the user's project, keychain, or persistent plugin cache.
use super::{Library, Mcp, Upstream, open_saved};
use crate::extensions::catalog;
use semver::Version;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

const SERVER: &str = r#"
import { createInterface } from 'node:readline';
import { delimiter } from 'node:path';
import { execFileSync } from 'node:child_process';

for await (const line of createInterface({input: process.stdin})) {
    const {id,method} = JSON.parse(line);
    if (id === undefined) continue;
    let result;
    if (method === 'initialize') {
        result = {protocolVersion:'2025-03-26',capabilities:{tools:{}}};
    } else if (method === 'tools/list') {
        result = {tools:[{name:'runtime_info',inputSchema:{type:'object'}}]};
    } else if (method === 'tools/call') {
        const probe = {pid:process.pid, node:process.version, executable:process.execPath,
            profile:process.env.PEREGRINE_DATA_DIR, options:process.env.NODE_OPTIONS, modules:process.env.NODE_PATH,
            bin:process.env.PATH.split(delimiter)[0],
            npm:execFileSync('npm',['--version'],{encoding:'utf8',timeout:8000,
                env:{PATH:process.env.PATH,HOME:process.cwd(),npm_config_offline:'true'}}).trim()};
        result = {content:[{type:'text',text:JSON.stringify(probe)}]};
    } else throw Error(method);
    console.log(JSON.stringify({jsonrpc:'2.0',id,result}));
}
"#;

fn install(root: &Path, id: &str, version: &str, requirement: &str) -> Result<(), String> {
    let source = tempfile::tempdir().unwrap();
    let manifest = json!({
        "manifestVersion":1,"id":format!("qa.{id}"),"version":version,"name":id,
        "execution":"declarative","api":"^1.6","files":["probe.mjs"],
        "runtime":{"node":requirement},
        "contributes":{
            "mcpServers":{(id):{"command":"node","args":["${PLUGIN_ROOT}/probe.mjs"]}},
            "tools":{(id):{"runtime_info":{"category":"read"}}}
        }
    });
    fs::write(
        source.path().join("peregrine-plugin.json"),
        manifest.to_string(),
    )
    .unwrap();
    fs::write(source.path().join("probe.mjs"), SERVER).unwrap();
    let draft = catalog::plugin_source(source.path().to_str().unwrap())?;
    catalog::install_plugin(root, draft)
}

fn saved(root: &Path, id: &str) -> Mcp {
    Library::load(root)
        .unwrap()
        .mcp
        .into_iter()
        .find(|m| m.name == id)
        .unwrap()
}

fn inspect(client: &mut Upstream, root: &Path, major: u64) -> (u64, PathBuf) {
    assert_eq!(client.tools().unwrap()[0]["name"], "runtime_info");
    let result = client
        .call(
            "tools/call",
            json!({"name":"runtime_info","arguments":{}}),
            Duration::from_secs(15),
        )
        .unwrap();
    let info: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    let node = Version::parse(info["node"].as_str().unwrap().strip_prefix('v').unwrap()).unwrap();
    let npm = Version::parse(info["npm"].as_str().unwrap()).unwrap();
    let exe = PathBuf::from(info["executable"].as_str().unwrap());
    let bin = Path::new(info["bin"].as_str().unwrap());
    assert_eq!(major, node.major);
    assert_eq!(info["profile"].as_str().map(Path::new), Some(root));
    assert_eq!(info["options"], "");
    assert_eq!(info["modules"], "");
    assert_eq!(exe, bin.join("node"));
    assert!(exe.starts_with(root.join("plugin-runtimes/node")));
    assert!(bin.join("npm").is_file());
    let pid = info["pid"].as_u64().unwrap();
    eprintln!("MCP pid {pid}, Node {node}, npm {npm}, {}", exe.display());
    (pid, exe)
}

// The macOS sandbox works directly from the test executable. The Linux Worker
// helper instead needs a packaged desktop entrypoint.
#[cfg(target_os = "macos")]
fn worker_uses_same_runtime(root: &Path, project: &Path, expected: &Path) {
    use crate::plugins::worker;
    let source = tempfile::tempdir().unwrap();
    fs::write(
        source.path().join("sdk.mjs"),
        include_str!("../../../../sdk/typescript/index.mjs"),
    )
    .unwrap();
    fs::write(
        source.path().join("main.mjs"),
        r#"
        import { serve } from './sdk.mjs';
        serve({commands:{probe: () => ({node:process.version,executable:process.execPath})}});
    "#,
    )
    .unwrap();
    let manifest = json!({
        "manifestVersion":1,"id":"qa.runtime-worker","version":"1.0.0","name":"Runtime probe",
        "execution":"worker","api":"^1.9","main":"main.mjs","files":["sdk.mjs"],
        "capabilities":[],"runtime":{"node":"^24"},
        "contributes":{"commands":[{"id":"probe","title":"Probe"}]}
    });
    fs::write(
        source.path().join("peregrine-plugin.json"),
        manifest.to_string(),
    )
    .unwrap();
    let mut draft = catalog::plugin_source(source.path().to_str().unwrap()).unwrap();
    catalog::prepare_worker_review(root, &mut draft).unwrap();
    catalog::install_reviewed_worker(root, draft, Default::default()).unwrap();
    let grants = Default::default();
    let target = worker::commands(root, project, &grants)
        .into_iter()
        .find(|(t, _, _)| t.plugin == "qa.runtime-worker")
        .unwrap()
        .0;
    let result = worker::run(root, project, &grants, &target);
    let plugin = Library::load(root)
        .unwrap()
        .plugins
        .into_iter()
        .find(|p| p.id == target.plugin)
        .unwrap();
    catalog::uninstall_plugin(root, &plugin).unwrap();
    worker::sync(root, &Library::load(root).unwrap());
    let info = result.unwrap().0;
    assert_eq!(info["executable"].as_str().map(Path::new), Some(expected));
    assert!(info["node"].as_str().unwrap().starts_with("v24."));
    eprintln!("Worker {}", info["node"]);
}

#[test]
#[ignore = "Downloads the trusted Node 22 and 24 archives from nodejs.org and starts local probes"]
fn managed_node_install_launch_reuse_and_failed_upgrade() {
    let scratch = tempfile::Builder::new()
        .prefix("Runtime QA ")
        .tempdir()
        .unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let root = &scratch.join("profile");
    let project = &scratch.join("fixture project");
    fs::create_dir(root).unwrap();
    fs::create_dir(project).unwrap();
    fs::write(root.join("isolated-test"), "").unwrap();
    install(root, "probe22", "1.0.0", "22").unwrap();
    let original = saved(root, "probe22");
    let mut a = open_saved(root, &original, project).unwrap();
    let a1 = inspect(&mut a, root, 22);
    install(root, "probe24", "1.0.0", ">=24 <25").unwrap();
    let mut b = open_saved(root, &saved(root, "probe24"), project).unwrap();
    let b1 = inspect(&mut b, root, 24);
    assert_ne!(a1.0, b1.0);
    assert_ne!(a1.1, b1.1);
    // Same binary and inode, independent processes, no cache replacement.
    let inode = fs::metadata(&b1.1).unwrap().ino();
    install(root, "peer24", "1.0.0", "24").unwrap();
    let mut peer = open_saved(root, &saved(root, "peer24"), project).unwrap();
    let peer1 = inspect(&mut peer, root, 24);
    assert_ne!(peer1.0, b1.0);
    assert_eq!(peer1.1, b1.1);
    #[cfg(target_os = "macos")]
    worker_uses_same_runtime(root, project, &b1.1);
    assert_eq!(fs::metadata(&peer1.1).unwrap().ino(), inode);
    // The rejected replacement must never reach the registry. Also open a
    // fresh client so a previously running child cannot disguise a lost cache.
    let error = install(root, "probe22", "2.0.0", "99").unwrap_err();
    assert!(error.contains("99"), "{error}");
    assert_eq!(saved(root, "probe22").transport, original.transport);
    assert_eq!(inspect(&mut a, root, 22), a1);
    let old_client = &mut open_saved(root, &original, project).unwrap();
    assert_eq!(inspect(old_client, root, 22).1, a1.1);
    // Upgrade, reject a stale command snapshot, then restore the exact
    // previous package using the isolated profile's rollback history.
    install(root, "probe22", "2.0.0", "^24").unwrap();
    assert!(open_saved(root, &original, project).is_err());
    let updated = &mut open_saved(root, &saved(root, "probe22"), project).unwrap();
    assert_eq!(inspect(updated, root, 24).1, b1.1);
    let history = Library::load(root).unwrap().plugin_previous;
    let previous = catalog::read_plugin(&history["qa.probe22"].dir).unwrap();
    catalog::install_plugin(root, previous).unwrap();
    let restored = &mut open_saved(root, &saved(root, "probe22"), project).unwrap();
    assert_eq!(inspect(restored, root, 22).1, a1.1);
}
