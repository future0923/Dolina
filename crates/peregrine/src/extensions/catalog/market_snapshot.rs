//! Read a native market at one immutable Git commit. This module extracts bytes,
//! never trust: the caller still has to verify the author and reviewer signatures.
use super::{Result, err, valid_git_sha};
use crate::plugins::manifest;
use peregrine_plugin_api::{MAX_FRAME, WorkerManifest};
use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};
use serde::Deserialize;
use smol::{
    Timer, future,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const INDEX: &str = ".peregrine-plugin/marketplace.json";
const REVIEWS: &str = ".peregrine-plugin/reviews.json";
const MIB: usize = 1024 * 1024;
const BAD_OBJECT: &str = "市场 Git 对象缺失、类型错误或已损坏";
const TOO_LARGE: &str = "市场文件或目录超过大小限制";
const BAD_PATH: &str = "市场路径无效、重名或含链接与特殊文件";

pub(super) fn private_dir() -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("peregrine-market-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().map_err(err)
}

pub(crate) struct Snapshot {
    objects: PathBuf,
    tree: String,
}

pub(crate) struct Package {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) source: String,
    pub(crate) release: Vec<u8>,
    pub(crate) dir: TempDir,
}

// Keep the existing discovery metadata extensible. Typed fields prevent two
// different name/source/release keys from selecting different signed material.
#[derive(Deserialize)]
struct Catalog {
    plugins: Vec<Listing>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listing {
    name: String,
    source: Option<serde_json::Value>,
    version: Option<String>,
    worker_release: Option<String>,
}

impl Snapshot {
    pub(crate) fn open(repo: &Path, commit: &str) -> Result<Self> {
        if !valid_git_sha(commit) {
            return Err("市场需要完整的 Git 提交编号".into());
        }
        let root = repo.canonicalize().map_err(err)?;
        let git = match root.join(".git").symlink_metadata() {
            Ok(meta) if meta.is_dir() => root.join(".git"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => root,
            _ => return Err(BAD_PATH.into()),
        };
        let objects = git.join("objects");
        if !git
            .join("HEAD")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
            || !objects.symlink_metadata().is_ok_and(|m| m.is_dir())
        {
            return Err("需要完整的本地 Git 市场仓库".into());
        }
        let mut git = Reader::open(&objects)?;
        let raw = git.read(&commit.to_ascii_lowercase(), "commit", MIB)?;
        let tree = raw
            .split(|b| *b == b'\n')
            .next()
            .and_then(|line| line.strip_prefix(b"tree "))
            .and_then(|hash| std::str::from_utf8(hash).ok())
            .filter(|hash| valid_git_sha(hash))
            .ok_or(BAD_OBJECT)?
            .to_ascii_lowercase();
        Ok(Self { objects, tree })
    }

    pub(crate) fn reviews(&self) -> Result<Vec<u8>> {
        Reader::open(&self.objects)?.file(&self.tree, REVIEWS, MIB)
    }

    pub(crate) fn entry(&self, name: &str) -> Result<Package> {
        let mut git = Reader::open(&self.objects)?;
        let index = git.file(&self.tree, INDEX, MIB)?;
        // serde also accepts positional arrays for named structs. Do not
        // permit a second interpretation of the native marketplace format.
        let raw: serde_json::Value = serde_json::from_slice(&index).map_err(err)?;
        if raw["plugins"]
            .as_array()
            .is_none_or(|rows| rows.iter().any(|r| !r.is_object()))
        {
            return Err("市场目录需要 plugins 对象列表".into());
        }
        let catalog: Catalog = serde_json::from_slice(&index).map_err(err)?;
        let folded = name.to_lowercase();
        let mut entries = catalog
            .plugins
            .into_iter()
            .filter(|item| item.name.to_lowercase() == folded);
        let item = entries.next().ok_or("找不到指定市场条目")?;
        if item.name != name
            || name.trim().is_empty()
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
            || entries.next().is_some()
        {
            return Err("市场条目名称无效或重复".into());
        }
        let Some(serde_json::Value::String(source)) = item.source else {
            return Err("市场 Worker 必须来自同仓库的普通目录".into());
        };
        let version = item.version.ok_or("市场条目缺少版本")?;
        semver::Version::parse(&version).map_err(err)?;
        let release = item.worker_release.ok_or("市场条目缺少作者签名")?;
        let path = source.strip_prefix("./").unwrap_or(&source);
        validate_path(path)?;
        validate_path(&release)?;
        let release = format!(".peregrine-plugin/{release}");
        if matches!(release.as_str(), REVIEWS | INDEX) {
            return Err(BAD_PATH.into());
        }
        let release = git.file(&self.tree, &release, 64 * 1024)?;
        git.file(&self.tree, REVIEWS, MIB)?;
        let root = git.find(&self.tree, path, Kind::Tree)?;
        let dir = git.package(&root, &version)?;
        Ok(Package {
            name: item.name,
            version,
            source,
            release,
            dir,
        })
    }
}

pub(super) fn validate_path(path: &str) -> Result<()> {
    if path.len() > 4096
        || path.split('/').count() > 17
        || path.split('/').any(|part| {
            part.is_empty()
                || part.len() > 255
                || part.starts_with('.')
                || part.ends_with([' ', '.'])
                || part.contains([':', '\\'])
                || part.chars().any(char::is_control)
        })
    {
        return Err(BAD_PATH.into());
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Kind {
    Tree,
    File,
    Other,
}
type Tree = BTreeMap<String, (Kind, String)>;

// Use an empty private repository with *only* the market's object database.
// No worktree, local config, refs/replace, filters, fsmonitor or hooks. Raw
// cat-file --batch also works with packed objects without following a pathspec.
struct Reader {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    _repo: TempDir,
    deadline: Instant,
    tree_budget: usize,
}

impl Reader {
    fn open(objects: &Path) -> Result<Self> {
        if objects.canonicalize().map_err(err)? != objects
            || !matches!(objects.join("info/alternates").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err("市场对象库不能引用其他仓库".into());
        }
        let repo = private_dir()?;
        fs::create_dir(repo.path().join("refs")).map_err(err)?;
        fs::write(repo.path().join("HEAD"), b"ref: refs/heads/unused\n").map_err(err)?;
        let mut child = Command::new(if cfg!(unix) { "/usr/bin/git" } else { "git" })
            .current_dir(repo.path())
            .env_clear()
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_OBJECT_DIRECTORY", objects)
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "--no-optional-locks",
                "--git-dir=.",
                "-c",
                "core.hooksPath=/dev/null",
                "cat-file",
                "--batch",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(err)?;
        Ok(Self {
            input: child.stdin.take().ok_or(BAD_OBJECT)?,
            output: BufReader::new(child.stdout.take().ok_or(BAD_OBJECT)?),
            _child: child,
            _repo: repo,
            deadline: Instant::now() + Duration::from_secs(20),
            tree_budget: 16 * MIB,
        })
    }

    fn read(&mut self, oid: &str, kind: &str, limit: usize) -> Result<Vec<u8>> {
        let deadline = self.deadline;
        smol::block_on(future::race(
            async {
                self.input
                    .write_all(format!("{oid}\n").as_bytes())
                    .await
                    .map_err(err)?;
                let mut line = String::new();
                (&mut self.output)
                    .take(128)
                    .read_line(&mut line)
                    .await
                    .map_err(err)?;
                let size: usize = line
                    .strip_prefix(&format!("{oid} {kind} "))
                    .and_then(|s| s.strip_suffix('\n'))
                    .and_then(|s| s.parse().ok())
                    .ok_or(BAD_OBJECT)?;
                if size > limit {
                    return Err(TOO_LARGE.into());
                }
                let mut body = vec![0; size + 1];
                self.output.read_exact(&mut body).await.map_err(err)?;
                if body.pop() != Some(b'\n') {
                    return Err(BAD_OBJECT.into());
                }
                // Git SHA-1 names pin object identity only. Package trust is
                // established separately with SHA-256 and Ed25519.
                let mut hash = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
                hash.update(format!("{kind} {size}\0").as_bytes());
                hash.update(&body);
                if hex(hash.finish().as_ref()) != oid {
                    return Err(BAD_OBJECT.into());
                }
                Ok(body)
            },
            async {
                Timer::at(deadline).await;
                Err("读取市场 Git 对象超时".into())
            },
        ))
    }

    fn tree(&mut self, oid: &str) -> Result<Tree> {
        let data = self.read(oid, "tree", self.tree_budget.min(4 * MIB))?;
        self.tree_budget -= data.len();
        let mut raw = data.as_slice();
        let mut tree = Tree::new();
        let mut folded = BTreeSet::new();
        // Each raw entry is mode SP component NUL 20-byte object ID.
        while !raw.is_empty() {
            let end = raw.iter().position(|b| *b == 0).ok_or(BAD_OBJECT)?;
            let (mode, name) = std::str::from_utf8(&raw[..end])
                .map_err(err)?
                .split_once(' ')
                .ok_or(BAD_OBJECT)?;
            if name.is_empty()
                || name.len() > 255
                || name.contains('/')
                || !folded.insert(name.to_lowercase())
            {
                return Err(BAD_PATH.into());
            }
            let kind = match mode {
                "40000" => Kind::Tree,
                "100644" | "100755" => Kind::File,
                _ => Kind::Other,
            };
            let id = raw.get(end + 1..end + 21).ok_or(BAD_OBJECT)?;
            tree.insert(name.to_owned(), (kind, hex(id)));
            raw = &raw[end + 21..];
        }
        Ok(tree)
    }

    fn find(&mut self, root: &str, path: &str, kind: Kind) -> Result<String> {
        let mut current = (Kind::Tree, root.to_owned());
        for name in path.split('/') {
            if current.0 != Kind::Tree {
                return Err(BAD_PATH.into());
            }
            current = self
                .tree(&current.1)?
                .remove(name)
                .ok_or("市场缺少声明的目录或签名文件")?;
        }
        if current.0 != kind {
            return Err(BAD_PATH.into());
        }
        Ok(current.1)
    }

    fn file(&mut self, root: &str, path: &str, limit: usize) -> Result<Vec<u8>> {
        let id = self.find(root, path, Kind::File)?;
        let bytes = self.read(&id, "blob", limit)?;
        if bytes.is_empty() {
            return Err("市场清单或签名文件为空".into());
        }
        Ok(bytes)
    }

    fn package(&mut self, tree: &str, version: &str) -> Result<TempDir> {
        let raw = self.file(tree, manifest::FILE, 256 * 1024)?;
        let worker: WorkerManifest = serde_json::from_slice(&raw).map_err(err)?;
        if raw.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
            || worker.execution != "worker"
            || worker.manifest_version != 1
            || worker.api != "^1.7"
            || !manifest::namespace_id(&worker.id)
            || worker.version != version
            || !worker.main.ends_with(".mjs")
            || worker.files.len() > 125
        {
            return Err("市场 Worker 清单、版本或入口无效".into());
        }
        let mut expected = BTreeSet::from([manifest::FILE.to_owned()]);
        for path in std::iter::once(worker.main).chain(worker.files) {
            validate_path(&path)?;
            if !expected.insert(path) {
                return Err("Worker 声明了重复文件".into());
            }
        }
        let dir = private_dir()?;
        let mut remaining = 32 * MIB;
        self.write_tree(tree, dir.path(), "", &mut expected, &mut remaining)?;
        if !expected.is_empty() {
            return Err("Worker 缺少清单声明的文件".into());
        }
        Ok(dir)
    }

    fn write_tree(
        &mut self,
        oid: &str,
        root: &Path,
        prefix: &str,
        expected: &mut BTreeSet<String>,
        remaining: &mut usize,
    ) -> Result<()> {
        let entries = self.tree(oid)?;
        if entries.is_empty() || entries.len() > expected.len() {
            return Err("Worker 包内有多余文件或目录".into());
        }
        for (name, (kind, id)) in entries {
            let relative = format!("{prefix}{name}");
            validate_path(&relative)?;
            let path = root.join(&relative);
            match kind {
                Kind::Tree => {
                    let child = format!("{relative}/");
                    if !expected.iter().any(|p| p.starts_with(&child)) {
                        return Err(BAD_PATH.into());
                    }
                    fs::create_dir(&path).map_err(err)?;
                    self.write_tree(&id, root, &child, expected, remaining)?;
                }
                Kind::File if expected.remove(&relative) => {
                    let body = self.read(&id, "blob", MAX_FRAME.min(*remaining))?;
                    *remaining -= body.len();
                    File::create_new(&path)
                        .and_then(|mut f| f.write_all(&body))
                        .map_err(err)?;
                }
                _ => return Err(BAD_PATH.into()),
            }
        }
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut value = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        value.push(DIGITS[(byte >> 4) as usize] as char);
        value.push(DIGITS[(byte & 15) as usize] as char);
    }
    value
}

#[cfg(test)]
mod tests;
