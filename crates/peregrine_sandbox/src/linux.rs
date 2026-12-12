//! Landlock confines files and what may be executed; seccomp confines
//! sockets, since Landlock's own network rules need Linux 6.7.

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};

use landlock::{
    ABI, Access, AccessFs, BitFlags, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus, path_beneath_rules,
};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule, TargetArch,
};

use crate::Rules;

/// The newest Landlock version we ask for; older kernels enforce what they know.
const ABI_WANTED: ABI = ABI::V3;
const SYSTEM_READ: &[&str] = &["/usr", "/lib", "/lib32", "/lib64", "/etc", "/proc", "/sys", "/dev/urandom", "/dev/random", "/dev/null"];
const PROGRAMS: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/usr/local/bin", "/usr/lib", "/lib", "/lib64", "/usr/libexec"];
/// `/etc/resolv.conf` usually points here on systemd distributions.
const RESOLVER: &[&str] = &["/run/systemd/resolve", "/run/resolvconf", "/run/NetworkManager"];

pub(crate) fn check() -> Result<(), String> {
    // landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)
    let version = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<u8>(), 0usize, 1u32) };
    if version >= 3 { Ok(()) } else { Err("需要启用 Landlock ABI v3 或更高版本".into()) }
}

/// The program interpreter (dynamic loader) named in an ELF executable.
/// Running Node opens it with execute access, so it must be allowed.
pub(crate) fn interpreter(binary: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(binary).ok()?;
    if bytes.get(..4)? != b"\x7fELF" || *bytes.get(4)? != 2 || *bytes.get(5)? != 1 { return None; }
    let u16_at = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let u64_at = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    let table = usize::try_from(u64_at(0x20)?).ok()?;
    let size = usize::from(u16_at(0x36)?);
    let count = usize::from(u16_at(0x38)?);
    (0..count).find_map(|index| {
        let header = table.checked_add(index.checked_mul(size)?)?;
        if u32_at(header)? != 3 { return None; }
        let offset = usize::try_from(u64_at(header + 8)?).ok()?;
        let length = usize::try_from(u64_at(header + 32)?).ok()?;
        let raw = bytes.get(offset..offset.checked_add(length)?)?;
        let text = std::str::from_utf8(raw.split(|byte| *byte == 0).next()?).ok()?;
        Some(PathBuf::from(text))
    })
}

fn landlock(rules: &Rules) -> Result<(), String> {
    let abi = ABI_WANTED;
    let read: BitFlags<AccessFs> = AccessFs::ReadFile | AccessFs::ReadDir;
    let run = read | AccessFs::Execute;
    let write = AccessFs::from_all(abi) & !AccessFs::Execute;
    let mut executables = vec![rules.node.clone()];
    executables.extend(interpreter(&rules.node));
    let mut readable: Vec<PathBuf> = SYSTEM_READ.iter().map(PathBuf::from).collect();
    readable.push(rules.package.clone());
    if rules.network { readable.extend(RESOLVER.iter().map(PathBuf::from)); }
    let mut ruleset = Ruleset::default()
        .handle_access(AccessFs::from_all(abi)).map_err(|error| error.to_string())?
        .create().map_err(|error| error.to_string())?
        .add_rules(path_beneath_rules(&readable, read)).map_err(|error| error.to_string())?
        .add_rules(path_beneath_rules(&executables, run)).map_err(|error| error.to_string())?
        .add_rules(path_beneath_rules([&rules.data, &rules.temp, &PathBuf::from("/dev/null")], write)).map_err(|error| error.to_string())?;
    if rules.process {
        ruleset = ruleset.add_rules(path_beneath_rules(PROGRAMS, run)).map_err(|error| error.to_string())?;
    }
    let status = ruleset.restrict_self().map_err(|error| error.to_string())?;
    if status.ruleset != RulesetStatus::FullyEnforced {
        return Err("Landlock 未能完整应用文件访问规则".into());
    }
    Ok(())
}

fn arch() -> Result<TargetArch, String> {
    if cfg!(target_arch = "x86_64") { Ok(TargetArch::x86_64) }
    else if cfg!(target_arch = "aarch64") { Ok(TargetArch::aarch64) }
    else { Err("这个处理器架构还不支持".into()) }
}

/// Refuses `io_uring` always (its socket and connect bypass seccomp), and
/// every socket but a Unix one unless the plugin may use the network.
pub(crate) fn filter(network: bool) -> Result<BpfProgram, String> {
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    rules.insert(libc::SYS_io_uring_setup, vec![]);
    if !network {
        let local = SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, libc::AF_UNIX as u64)
            .map_err(|error| error.to_string())?;
        rules.insert(libc::SYS_socket, vec![SeccompRule::new(vec![local]).map_err(|error| error.to_string())?]);
    }
    let filter = SeccompFilter::new(rules, SeccompAction::Allow, SeccompAction::Errno(libc::EACCES as u32), arch()?)
        .map_err(|error| error.to_string())?;
    filter.try_into().map_err(|error: seccompiler::BackendError| error.to_string())
}

pub(crate) fn exec(rules: &Rules) -> Result<i32, String> {
    check()?;
    let program = filter(rules.network)?;
    landlock(rules)?;
    seccompiler::apply_filter(&program).map_err(|error| error.to_string())?;
    let error = std::process::Command::new(&rules.node).arg(&rules.entry).current_dir(&rules.package)
        .env("TMPDIR", &rules.temp).exec();
    Err(format!("启动 Node 失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_dynamic_loader_of_a_real_binary() {
        let loader = interpreter(Path::new("/bin/sh")).expect("/bin/sh is dynamically linked");
        assert!(loader.to_string_lossy().contains("ld-linux"), "{loader:?}");
        assert!(interpreter(Path::new("/etc/hostname")).is_none());
    }

    #[test]
    fn filters_build_for_both_policies() {
        assert!(filter(false).unwrap().len() > filter(true).unwrap().len());
    }
}
