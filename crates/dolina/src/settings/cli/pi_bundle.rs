//! Standalone Pi releases contain resources next to the executable. Install the
//! whole verified tree next to the old one, then atomically exchange one link.
use super::{Install, Update, Version, version};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Bundle {
    link: PathBuf,
    original: PathBuf,
    directory_link: bool,
}

fn asset() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("pi-darwin-arm64.tar.gz"),
        ("macos", "x86_64") => Some("pi-darwin-x64.tar.gz"),
        ("linux", "aarch64") => Some("pi-linux-arm64.tar.gz"),
        ("linux", "x86_64") => Some("pi-linux-x64.tar.gz"),
        _ => None,
    }
}

fn manifest_matches(dir: &Path, package: &str, expected: &Version) -> bool {
    let Ok(file) = fs::File::open(dir.join("package.json")) else {
        return false;
    };
    let Ok(data) = serde_json::from_reader::<_, serde_json::Value>(file.take(128 * 1024)) else {
        return false;
    };
    data["name"] == package && data["version"] == expected.to_string()
}

impl Bundle {
    pub(super) fn detect(bin: &Path, real: &Path, installed: &Version, package: &str) -> Option<Self> {
        asset()?;
        let dir = real.parent()?;
        if !bin.is_absolute()
            || !bin.ends_with("pi")
            || !real.ends_with("pi")
            || !(dir.ends_with(format!("pi-{installed}")) || dir.ends_with("pi"))
            || real
                .components()
                .any(|c| c.as_os_str().to_string_lossy().ends_with(".app"))
            || !manifest_matches(dir, package, installed)
        {
            return None;
        }
        // Keep ~/.local/bin/pi -> .../pi-current/pi intact when present.
        let entry = match bin.read_link() {
            Ok(target) => bin.parent()?.join(target),
            Err(_) => bin.to_owned(),
        };
        let parent = entry.parent()?;
        let directory_link = parent.ends_with("pi-current") && parent.is_symlink();
        let link = if directory_link {
            if !entry.ends_with("pi") || parent.canonicalize().ok()? != dir {
                return None;
            }
            parent.to_owned()
        } else {
            if parent.canonicalize().ok()? != dir || !entry.ends_with("pi") {
                return None;
            }
            bin.to_owned()
        };
        let original = link.read_link().ok()?;
        Some(Self {
            link,
            original,
            directory_link,
        })
    }

    pub(super) fn update(&self, job: &Update) -> Result<(), String> {
        let root = job
            .install
            .real
            .parent()
            .and_then(Path::parent)
            .ok_or("无法定位 Pi 安装目录")?;
        let stage = tempfile::Builder::new()
            .prefix(".pi-update-")
            .tempdir_in(root)
            .map_err(|_| "无法写入 Pi 安装目录")?;
        download(&job.target, stage.path())?;
        self.activate(job, stage)
    }

    fn activate(&self, job: &Update, stage: tempfile::TempDir) -> Result<(), String> {
        let install = &job.install;
        let unpacked = stage.path().join("pi");
        let dest = stage.path().parent().unwrap().join(format!("pi-{}", job.target));
        let probe = |bin: &Path| agent_core::version(bin).ok().and_then(|v| version(&v)).as_ref() == Some(&job.target);
        if !manifest_matches(&unpacked, install.package, &job.target) || !probe(&unpacked.join("pi")) {
            return Err("Pi 安装包版本验证失败".into());
        }
        let next = stage.path().join("next");
        let target = if self.directory_link
            && self.original.is_relative()
            && self.link.parent().and_then(|p| p.canonicalize().ok()).as_deref() == dest.parent()
        {
            PathBuf::from(dest.file_name().unwrap())
        } else if self.directory_link {
            dest.clone()
        } else {
            dest.join("pi")
        };
        symlink(&target, &next).map_err(|_| "无法创建 Pi 版本链接")?;
        if Install::detect(job.agent, &install.binary, &job.before).as_ref() != Some(install) {
            return Err("安装已变化，请重新检测".into());
        }
        renameat_with(CWD, &unpacked, CWD, &dest, RenameFlags::NOREPLACE)
            .map_err(|_| "无法创建 Pi 新版本目录，请检查权限或同名目录")?;
        let swap = || renameat_with(CWD, &next, CWD, &self.link, RenameFlags::EXCHANGE);
        let reason = if swap().is_err() {
            "无法切换 Pi 版本"
        } else {
            if next.read_link().ok().as_ref() == Some(&self.original)
                && install.binary.canonicalize().ok() == Some(dest.join("pi"))
                && probe(&install.binary)
            {
                return Ok(());
            }
            if self.link.read_link().ok().as_ref() != Some(&target) || swap().is_err() {
                let _ = stage.keep();
                return Err("Pi 链接已变化，无法自动回退，请重新检测".into());
            }
            "Pi 验证失败，已恢复原链接"
        };
        // Only reclaim the freshly staged directory after the old link is back.
        let _ = renameat_with(CWD, &dest, CWD, &unpacked, RenameFlags::NOREPLACE);
        Err(reason.into())
    }
}

fn download(target: &Version, stage: &Path) -> Result<(), String> {
    let asset = asset().ok_or("Pi 暂不支持此平台")?;
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(240))
        .build()
        .map_err(|_| "无法初始化 Pi 下载")?;
    let get = |name: &str| {
        client
            .get(format!(
                "https://github.com/earendil-works/pi/releases/download/v{target}/{name}"
            ))
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|_| "无法下载 Pi，请检查网络后重试")
    };
    let mut sums = String::new();
    get("SHA256SUMS")?
        .take(64 * 1024)
        .read_to_string(&mut sums)
        .map_err(|_| "无法读取 Pi 校验文件")?;
    let digest = sums
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            let hash = fields.next()?;
            (fields.next()? == asset && fields.next().is_none()).then_some(hash)
        })
        .ok_or("未找到 Pi 安装包校验值")?;
    verify_and_unpack(get(asset)?, digest, stage)
}

fn verify_and_unpack(input: impl Read, digest: &str, stage: &Path) -> Result<(), String> {
    let mut file = tempfile::tempfile_in(stage).map_err(|_| "无法创建 Pi 下载文件")?;
    let limit = 256 * 1024 * 1024;
    std::io::copy(&mut input.take(limit + 1), &mut file).map_err(|_| "Pi 下载中断")?;
    file.rewind().map_err(|_| "无法读取 Pi 安装包")?;
    let mut hash = Sha256::new();
    let size = std::io::copy(&mut file, &mut hash).map_err(|_| "无法校验 Pi 安装包")?;
    if size > limit || format!("{:x}", hash.finalize()) != digest {
        return Err("Pi 安装包校验失败".into());
    }
    file.rewind().map_err(|_| "无法读取 Pi 安装包")?;
    unpack(file, stage).map_err(|_| "无法解压 Pi 安装包".into())
}

fn unpack(file: impl Read, stage: &Path) -> std::io::Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file).take(512 * 1024 * 1024));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let ty = entry.header().entry_type();
        if !(ty.is_file() || ty.is_dir())
            || !entry.path()?.starts_with("pi")
            || entry.path()?.components().any(|c| c == std::path::Component::ParentDir)
            || !entry.unpack_in(stage)?
        {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{AgentKind, Check, Source};
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture(dir: &Path, version: &str, script: &str) {
        fs::create_dir_all(dir).unwrap();
        let manifest = serde_json::json!({"name":"@earendil-works/pi-coding-agent","version":version});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("pi"), format!("#!/bin/sh\n{script}\necho {version}\n")).unwrap();
        fs::set_permissions(dir.join("pi"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn standalone_pi_switches_the_actual_entry_and_keeps_old_release() {
        for current in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let bin = root.join("pi");
            fixture(&root.join("pi-1.7.0"), "1.7.0", "");
            if current {
                symlink("pi-1.7.0", root.join("pi-current")).unwrap();
                symlink(root.join("pi-current/pi"), &bin).unwrap();
            } else {
                symlink("pi-1.7.0/pi", &bin).unwrap();
            }
            let check = Update::check_with(AgentKind::Pi, &bin, "1.7.0", || version("1.10.0"));
            let Check::Available(job) = check else {
                panic!("Pi missing from update queue")
            };
            let Source::PiBundle(bundle) = &job.install.source else {
                panic!("expected standalone Pi")
            };
            let stage = |script: &str| {
                let stage = tempfile::tempdir_in(&root).unwrap();
                fixture(&stage.path().join("pi"), "1.10.0", script);
                stage
            };
            let original = bundle.link.read_link().unwrap();
            // Candidate runs in staging but fails via the user's normal entry point.
            let failure = bundle
                .activate(&job, stage(r#"case "$0" in */pi/pi) ;; *) exit 1;; esac"#))
                .unwrap_err();
            assert!(failure.contains("已恢复"), "{failure}");
            assert_eq!(bundle.link.read_link().unwrap(), original);
            assert_eq!(agent_core::version(&bin).unwrap(), "1.7.0");
            let dest = root.join("pi-1.10.0");
            assert!(!dest.exists());
            fs::create_dir(&dest).unwrap();
            assert!(bundle.activate(&job, stage("")).is_err());
            fs::remove_dir(dest).unwrap();
            bundle.activate(&job, stage("")).unwrap();
            assert_eq!(agent_core::version(&bin).unwrap(), "1.10.0");
            assert_eq!(agent_core::version(&root.join("pi-1.7.0/pi")).unwrap(), "1.7.0");
            assert!(bundle.activate(&job, stage("")).unwrap_err().contains("安装已变化"));
            let next = Update::check_with(AgentKind::Pi, &bin, "1.10.0", || version("1.11.0"));
            assert!(matches!(next, Check::Available(_)));
        }
    }

    #[test]
    fn corrupt_download_is_rejected_before_unpacking() {
        let temp = tempfile::tempdir().unwrap();
        let result = verify_and_unpack(&b"corrupt"[..], &"0".repeat(64), temp.path());
        assert_eq!(result.unwrap_err(), "Pi 安装包校验失败");
        assert!(!temp.path().join("pi").exists());
    }
}
