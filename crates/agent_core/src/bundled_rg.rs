//! Only the running application's own, pinned rg can extend the Agent PATH.
//! Nothing here runs a program, reads a project setting or installs software.
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::{env, fs, process::Command};

#[derive(Clone)]
pub(super) struct BundledRg {
    pub file: PathBuf,
    pub digest: String,
    size: u64,
}

fn layout(exe: &Path, os: &str) -> Option<(PathBuf, &'static str)> {
    let dir = exe.parent()?;
    let (root, target) = match os {
        "macos" if dir.ends_with("Contents/MacOS") => {
            (dir.parent()?.join("Resources"), "apple-darwin")
        }
        "windows" => (dir.to_owned(), "pc-windows-msvc"),
        "linux" if dir.ends_with("bin") => (
            dir.parent()?.join("libexec/peregrine"),
            "unknown-linux-musl",
        ),
        _ => return None,
    };
    let name = if os == "windows" { "rg.exe" } else { "rg" };
    Some((root.join("peregrine-path").join(name), target))
}

impl BundledRg {
    fn installed() -> Option<Self> {
        let (file, platform) = layout(&env::current_exe().ok()?, env::consts::OS)?;
        let key = format!("{}-{platform}", env::consts::ARCH);
        let pins: serde_json::Value = serde_json::from_str(include_str!("../rg.json")).ok()?;
        let pin = &pins["targets"][key];
        // Publisher signing changes the binary. Bind the resulting hash to the
        // host at compile time, never to an editable file next to the tool.
        let (digest, size) = match option_env!("PEREGRINE_SIGNED_RG_SHA256") {
            Some(hash) if cfg!(any(target_os = "macos", windows)) => {
                (hash, option_env!("PEREGRINE_SIGNED_RG_SIZE")?.parse().ok()?)
            }
            _ => (pin["sha256"].as_str()?, pin["size"].as_u64()?),
        };
        Some(Self {
            file,
            digest: digest.into(),
            size,
        })
    }

    fn verified(&self) -> Option<()> {
        let dir = self.file.parent()?;
        if fs::symlink_metadata(dir).ok()?.file_type().is_symlink() {
            return None;
        }
        // PATH must not expose siblings (including shell shims and scripts).
        let mut entries = fs::read_dir(dir).ok()?;
        if entries.next()?.ok()?.path() != self.file || entries.next().is_some() {
            return None;
        }
        let meta = fs::symlink_metadata(&self.file).ok()?;
        if !meta.is_file() || meta.len() != self.size || !crate::executable(&self.file) {
            return None;
        }
        let data = fs::read(&self.file).ok()?;
        (format!("{:x}", Sha256::digest(data)) == self.digest).then_some(())
    }

    pub fn matches(&self, file: &Path) -> bool {
        self.file == file && self.verified().is_some()
    }

    fn append(self, command: &mut Command) -> Option<Self> {
        let path = super::runtime::configured(command, "PATH")?;
        let dir = self.file.parent()?;
        if path.is_empty() || env::split_paths(&path).any(|p| p == dir) {
            return None;
        }
        self.verified()?;
        let amended = env::join_paths(env::split_paths(&path).chain([dir.to_owned()])).ok()?;
        command.env("PATH", amended);
        Some(self)
    }
}

pub(super) fn attach(command: &mut Command, spawn: &crate::Spawn) -> Option<BundledRg> {
    // Explicit replacement environments are authoritative.
    if spawn
        .env
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("PATH"))
    {
        return None;
    }
    BundledRg::installed()?.append(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::runtime::{SearchProbe, configured};

    #[test]
    fn layouts_and_pins_cover_each_target() {
        let pins: serde_json::Value = serde_json::from_str(include_str!("../rg.json")).unwrap();
        for (os, exe, expected) in [
            (
                "macos",
                "安装 A.app/Contents/MacOS/peregrine",
                "安装 A.app/Contents/Resources/peregrine-path/rg",
            ),
            (
                "windows",
                "Peregrine/peregrine.exe",
                "Peregrine/peregrine-path/rg.exe",
            ),
            (
                "linux",
                "opt/bin/peregrine",
                "opt/libexec/peregrine/peregrine-path/rg",
            ),
        ] {
            let (file, suffix) = layout(Path::new(exe), os).unwrap();
            assert_eq!(file, Path::new(expected));
            for cpu in ["x86_64", "aarch64"] {
                let pin = &pins["targets"][format!("{cpu}-{suffix}")];
                assert_eq!(pin["sha256"].as_str().unwrap().len(), 64);
                assert_eq!(pin["archive_sha256"].as_str().unwrap().len(), 64);
            }
        }
        assert!(layout(Path::new("target/debug/peregrine"), "macos").is_none());
        assert!(layout(Path::new("target/debug/peregrine"), "linux").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn only_verified_fallback_is_a_candidate_and_it_never_shadows_the_user() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cwd = root.join("project");
        let bin = root.join("system");
        let dir = root.join("测试 A.app/Contents/Resources/peregrine-path");
        for d in [&dir, &bin, &cwd] {
            fs::create_dir_all(d).unwrap();
        }
        let file = dir.join("rg");
        let data = b"#!/bin/sh\necho package\n";
        let bundle = BundledRg {
            file: file.clone(),
            digest: format!("{:x}", Sha256::digest(data)),
            size: data.len() as u64,
        };
        let launch = || {
            let mut command = Command::new("/bin/sh");
            command
                .current_dir(&cwd)
                .env("PATH", &bin)
                .args(["-c", "rg"]);
            command
        };
        assert!(bundle.clone().append(&mut launch()).is_none());
        fs::write(&file, data).unwrap();
        assert!(bundle.clone().append(&mut launch()).is_none());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        let mut cmd = launch();
        let verified = bundle.clone().append(&mut cmd).unwrap();
        let paths: Vec<_> = env::split_paths(&configured(&cmd, "PATH").unwrap()).collect();
        assert_eq!(paths, vec![bin.clone(), dir.clone()]);
        assert_eq!(cmd.output().unwrap().stdout, b"package\n");
        let snapshot = |trusted| {
            let probe = SearchProbe::with_bundle(&cmd, trusted);
            let (data, _) = probe.wait_for_snapshot(crate::PermissionMode::Ask);
            serde_json::to_value(data).unwrap()["rg"].clone()
        };
        assert_eq!(snapshot(None), "unknown");
        assert_eq!(snapshot(Some(verified.clone())), "candidate");
        let mut probe = SearchProbe::with_bundle(&cmd, Some(verified.clone()));
        let (candidate, _) = probe.wait_for_snapshot(crate::PermissionMode::Ask);
        assert!(candidate.text().contains("rg -a -F -b -o"));
        assert!(!candidate.text().contains(&verified.digest));
        assert_eq!(probe.local_search(false)["bundled_rg"], verified.digest);
        for mode in [crate::PermissionMode::Plan, crate::PermissionMode::ReadOnly] {
            assert!(!probe.snapshot(mode).0.advise_bundled_rg());
        }
        fs::write(&file, b"#!/bin/sh\necho changed\n").unwrap();
        assert_eq!(snapshot(Some(verified)), "unknown");
        let mut other = launch();
        assert!(bundle.clone().append(&mut other).is_none());
        assert_eq!(configured(&other, "PATH").unwrap(), bin);
        fs::write(&file, data).unwrap();
        fs::write(dir.join("git"), b"unexpected").unwrap();
        assert!(bundle.clone().append(&mut launch()).is_none());
        fs::remove_file(dir.join("git")).unwrap();
        let user = bin.join("rg");
        fs::write(&user, b"#!/bin/sh\necho system\n").unwrap();
        fs::set_permissions(&user, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(cmd.output().unwrap().stdout, b"system\n");
        let mut probe = SearchProbe::with_bundle(&cmd, Some(bundle.clone()));
        let (system, _) = probe.wait_for_snapshot(crate::PermissionMode::Ask);
        assert_eq!(serde_json::to_value(system).unwrap()["rg"], "candidate");
        assert!(!system.advise_bundled_rg());
        assert!(probe.local_search(false)["bundled_rg"].is_null());
        assert_ne!(candidate, system);
        fs::remove_file(&file).unwrap();
        symlink(&user, &file).unwrap();
        assert!(bundle.append(&mut launch()).is_none());
    }
}
