//! P-11 on Linux and Windows: start a Worker's Node process confined to its
//! own files. Peregrine relaunches itself as `--plugin-sandbox <rules>`; this
//! crate turns that into a confined Node. macOS uses `sandbox-exec` instead,
//! in the app crate.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::container_name;

/// The command-line flag the host passes before the JSON rules.
pub const FLAG: &str = "--plugin-sandbox";

/// What the confined Node may reach. Paths are absolute.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    pub node: PathBuf,
    pub entry: PathBuf,
    /// The reviewed package snapshot; Node's working directory.
    pub package: PathBuf,
    /// The plugin's own data; created if missing.
    pub data: PathBuf,
    /// This run's private temporary directory.
    pub temp: PathBuf,
    pub network: bool,
    pub process: bool,
    /// Stable per plugin; names the Windows AppContainer.
    pub name: String,
}

/// Whether this platform confines Workers through this crate.
pub const fn supported() -> bool {
    cfg!(any(target_os = "linux", windows))
}

/// Checks, in the host, that the sandbox can be applied here. The error
/// explains why not; the Worker must then not start.
pub fn check() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    { linux::check() }
    #[cfg(windows)]
    { Ok(()) }
    #[cfg(not(any(target_os = "linux", windows)))]
    { Err("这个平台不用这个沙箱".into()) }
}

/// Runs the confined Node for `--plugin-sandbox <rules>` and returns the exit
/// code to use. On Linux this only returns if it failed: Node replaces this
/// process.
pub fn run(rules: &str) -> i32 {
    let rules: Rules = match serde_json::from_str(rules) {
        Ok(rules) => rules,
        Err(error) => { eprintln!("无法启动沙箱：规则无效：{error}"); return 121; }
    };
    if let Err(error) = std::fs::create_dir_all(&rules.data) {
        eprintln!("无法启动沙箱：建不了数据目录：{error}");
        return 121;
    }
    #[cfg(target_os = "linux")]
    let result = linux::exec(&rules);
    #[cfg(windows)]
    let result = windows::run(&rules);
    #[cfg(not(any(target_os = "linux", windows)))]
    let result: Result<i32, String> = Err("这个平台不用这个沙箱".into());
    match result {
        Ok(code) => code,
        Err(error) => { eprintln!("无法启动沙箱：{error}"); 121 }
    }
}
