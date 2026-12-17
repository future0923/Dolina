//! Immutable version directories. A short per-version gate serializes publication
//! and cleanup across processes. Readers retain a separate shared lease.
use super::{Node, artifacts, compatible, requirement};
use crate::extensions::{Library, Result, err};
use semver::Version;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

const RECEIPT: &str = ".dolina-integrity";
const NODE: &str = if cfg!(windows) {
    "bin/node.exe"
} else {
    "bin/node"
};
const NPM: &str = if cfg!(windows) {
    "bin/npm.cmd"
} else {
    "bin/npm"
};

fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}
fn base(root: &Path) -> PathBuf {
    root.join("plugin-runtimes").join("node").join(platform())
}

pub(super) fn directory(root: &Path) -> Result<PathBuf> {
    fs::create_dir_all(root).map_err(err)?;
    let mut dir = root.canonicalize().map_err(err)?;
    for name in ["plugin-runtimes", "node", &platform()] {
        dir.push(name);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(e) = builder.create(&dir)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(err(e));
        }
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err("Node 缓存目录不能使用链接".into());
        }
    }
    Ok(dir)
}

fn lock_file(parent: &Path, v: &Version, suffix: &str) -> Result<File> {
    let path = parent.join(format!(".{v}.{suffix}"));
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return Err("Node 缓存锁无效".into());
    }
    options.open(path).map_err(err)
}

fn gate(parent: &Path, v: &Version) -> Result<File> {
    let file = lock_file(parent, v, "gate")?;
    file.lock().map_err(err)?;
    Ok(file)
}

// Avoid rereading a 100+ MiB binary on every service launch. Cache only in
// memory on systems where we can compare inode and change time, not just mtime.
// Small files (including npm scripts) are always read, as is the first use in
// each process. Do not hold a global lock during I/O.
fn file_digest(path: &Path, meta: &fs::Metadata) -> io::Result<[u8; 32]> {
    #[cfg(unix)]
    use std::{os::unix::fs::MetadataExt, sync::Mutex};
    #[cfg(unix)]
    type Identity = (u64, u64, i64, i64, u64);
    #[cfg(unix)]
    static LARGE: Mutex<Vec<(Identity, [u8; 32])>> = Mutex::new(Vec::new());
    #[cfg(unix)]
    let identity = |m: &fs::Metadata| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len());
    #[cfg(unix)]
    if meta.len() > 1024 * 1024
        && let Ok(items) = LARGE.lock()
        && let Some((_, digest)) = items.iter().find(|(id, _)| *id == identity(meta))
    {
        return Ok(*digest);
    }
    let mut file = File::open(path)?.take(meta.len() + 1);
    // Use ring's CPU-accelerated SHA-256 even in unoptimized plugin hosts.
    // Keep the exact receipt format and the extra-byte check for a growing file.
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 16 * 1024];
    let mut read = 0;
    loop {
        let n = match file.read(&mut buffer) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        read += n as u64;
    }
    if read != meta.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let digest = hash.finish().as_ref().try_into().expect("SHA-256 length");
    #[cfg(unix)]
    if meta.len() > 1024 * 1024
        && identity(&file.get_ref().metadata()?) == identity(meta)
        && let Ok(mut items) = LARGE.lock()
    {
        if items.len() >= 12 {
            items.remove(0);
        }
        items.push((identity(meta), digest));
    }
    Ok(digest)
}

#[test]
fn runtime_file_matches_existing_receipts_and_rejects_size_changes() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("node");
    let bytes = vec![0x5a; 64 * 1024 + 3];
    fs::write(&path, &bytes).unwrap();
    let meta = path.metadata().unwrap();
    let expected: [u8; 32] = Sha256::digest(&bytes).into();
    assert_eq!(file_digest(&path, &meta).unwrap(), expected);
    for n in [bytes.len() + 1, bytes.len() - 1] {
        fs::write(&path, vec![0x5a; n]).unwrap();
        assert_eq!(file_digest(&path, &meta).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}

// The SHA-256 of the *download* is always checked against built-in pins by
// artifacts::install. Protect the extracted tree from accidental modification too.
// Never execute a cached binary to find out what version it claims to be.
fn integrity(dir: &Path, version: &Version) -> io::Result<String> {
    fn visit(
        dir: &Path,
        depth: usize,
        hash: &mut Sha256,
        remaining: &mut u64,
        count: &mut usize,
    ) -> io::Result<()> {
        if depth > 48 || !dir.symlink_metadata()?.is_dir() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut names = Vec::new();
        for item in fs::read_dir(dir)? {
            *count = count.checked_sub(1).ok_or(io::ErrorKind::InvalidData)?;
            names.push(item?.file_name());
        }
        names.sort();
        for name in names {
            if depth == 0 && name == RECEIPT {
                continue;
            }
            let path = dir.join(&name);
            let bytes = name.as_encoded_bytes();
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
            let meta = path.symlink_metadata()?;
            if meta.is_dir() {
                hash.update([0]);
                visit(&path, depth + 1, hash, remaining, count)?;
                hash.update([2]);
            } else if meta.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                }
                *remaining = remaining
                    .checked_sub(meta.len())
                    .ok_or(io::ErrorKind::InvalidData)?;
                hash.update([1]);
                hash.update(meta.len().to_le_bytes());
                hash.update(file_digest(&path, &meta)?);
            } else {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    }
    let pin = artifacts::fingerprint(version).ok_or(io::ErrorKind::InvalidInput)?;
    if !agent_core::executable(&dir.join(NODE))
        || !agent_core::executable(&dir.join(NPM))
        || !dir.join("lib/node_modules/npm/bin/npm-cli.js").is_file()
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut hash = Sha256::new();
    let mut size = 512 * 1024 * 1024;
    let mut count = 12_000;
    visit(dir, 0, &mut hash, &mut size, &mut count)?;
    Ok(format!(
        "dolina-node-v1 {version} {pin} {:x}\n",
        hash.finalize()
    ))
}

// Destructive operations require a recognizable receipt even if the
// installation itself has been damaged or a pin has since been retired.
fn owned(dir: &Path, v: &Version) -> bool {
    let path = dir.join(RECEIPT);
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() < 256)
    {
        return false;
    }
    let Ok(data) = fs::read_to_string(path) else {
        return false;
    };
    let hex = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut parts = data.split_ascii_whitespace();
    parts.next() == Some("dolina-node-v1")
        && parts.next() == Some(v.to_string().as_str())
        && parts.next().is_some_and(hex)
        && parts.next().is_some_and(hex)
        && parts.next().is_none()
}

fn verified(dir: &Path, v: &Version) -> bool {
    let receipt = dir.join(RECEIPT);
    dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        && receipt
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() < 256)
        && fs::read_to_string(receipt)
            .is_ok_and(|stored| integrity(dir, v).is_ok_and(|actual| actual == stored))
}

fn lease(parent: &Path, v: &Version) -> Result<Node> {
    let shared = lock_file(parent, v, "use")?;
    shared.lock_shared().map_err(err)?;
    let dir = parent.join(v.to_string());
    let _ = File::options()
        .write(true)
        .open(dir.join(RECEIPT))
        .and_then(|f| f.set_modified(SystemTime::now()));
    Ok(Node {
        path: dir.join(NODE),
        _lease: Some(Arc::new(shared)),
    })
}

pub(super) fn cached(parent: &Path, v: &Version) -> Result<Option<Node>> {
    let dir = parent.join(v.to_string());
    if !dir.try_exists().map_err(err)? {
        return Ok(None);
    }
    let _gate = gate(parent, v)?;
    verified(&dir, v).then(|| lease(parent, v)).transpose()
}

pub(super) fn ensure(
    parent: &Path,
    v: &Version,
    install: impl Fn(&Version, &Path) -> Result<()>,
) -> Result<Node> {
    let _gate = gate(parent, v)?;
    let dir = parent.join(v.to_string());
    if verified(&dir, v) {
        return lease(parent, v);
    }
    let exclusive = lock_file(parent, v, "use")?;
    exclusive
        .try_lock()
        .map_err(|_| format!("Node {v} 有任务正在使用，请待其结束后再修复"))?;
    if let Ok(meta) = dir.symlink_metadata()
        && (!meta.is_dir() || !owned(&dir, v))
    {
        return Err("Node 目标目录存在未识别的文件，已保留原目录".into());
    }
    let work = tempfile::Builder::new()
        .prefix(".preparing-")
        .tempdir_in(parent)
        .map_err(err)?;
    let staged = work.path().join("runtime");
    fs::create_dir(&staged).map_err(err)?;
    install(v, &staged)?;
    let receipt = integrity(&staged, v).map_err(err)?;
    fs::write(staged.join(RECEIPT), receipt).map_err(err)?;
    let old = work.path().join("old");
    let exists = dir.try_exists().map_err(err)?;
    if exists {
        fs::rename(&dir, &old).map_err(err)?;
    }
    if let Err(e) = fs::rename(&staged, &dir) {
        if exists && fs::rename(&old, &dir).is_err() {
            let _ = work.keep();
        }
        return Err(err(e));
    }
    exclusive.unlock().map_err(err)?;
    lease(parent, v)
}

pub(super) fn collect(root: &Path, grace: Duration) -> Result<()> {
    if !base(root).is_dir() {
        return Ok(());
    }
    let parent = directory(root)?;
    for entry in fs::read_dir(&parent).map_err(err)? {
        let entry = entry.map_err(err)?;
        let Ok(v) = Version::parse(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        if !entry.file_type().map_err(err)?.is_dir()
            || entry.file_name() != v.to_string().as_str()
            || !v.pre.is_empty()
            || !v.build.is_empty()
        {
            continue;
        }
        let gate = lock_file(&parent, &v, "gate")?;
        if gate.try_lock().is_err() {
            continue;
        }
        let usage = lock_file(&parent, &v, "use")?;
        if usage.try_lock().is_err() {
            continue;
        }
        let receipt = entry.path().join(RECEIPT);
        if !owned(&entry.path(), &v)
            || !receipt.symlink_metadata().is_ok_and(|m| {
                m.is_file()
                    && m.len() < 256
                    && m.modified()
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age >= grace)
            })
        {
            continue;
        }
        let library = Library::load(root)?;
        if artifacts::fingerprint(&v).is_some()
            && library
                .plugins
                .iter()
                .chain(library.plugin_previous.values())
                .filter_map(requirement)
                .any(|req| compatible(req, &v))
        {
            continue;
        }
        let trash = tempfile::Builder::new()
            .prefix(".expired-")
            .tempdir_in(&parent)
            .map_err(err)?;
        fs::rename(entry.path(), trash.path().join("runtime")).map_err(err)?;
    }
    Ok(())
}
