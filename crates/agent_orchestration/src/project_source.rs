//! Read a host-selected set of committed Git blobs. The host identifies a
//! trusted local repository (including Git metadata), never the model. The
//! working tree is checked for drift but is never the source of returned text.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{ErrorKind, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use rustix::fs::{self as sys, Mode, OFlags};

use crate::{Error, Result};

pub(crate) const MAX_FILES: usize = 64;
pub(crate) const MAX_FILE: usize = 256 * 1024;
pub(crate) const MAX_TOTAL: usize = 1024 * 1024;

#[derive(PartialEq, Eq)]
pub(crate) struct SnapshotFiles {
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub head: String,
    pub files: BTreeMap<String, (String, bool)>,
}

pub(crate) fn valid_path(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains(['\\', ':'])
        && !path.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{206f}' | '\u{feff}')
        })
        && path.split('/').all(|part| {
            !part.is_empty()
                && part.len() <= 255
                && !part.ends_with('.')
                && part.trim() == part
                && !matches!(
                    part.to_ascii_lowercase().as_str(),
                    ".git" | "git~1" | ".gitattributes" | ".gitmodules"
                )
        })
}

/// Bounded, local-only Git for host-selected read probes and the private
/// candidate repository. Callers own the command and arguments.
pub(crate) fn run_git(
    path: &Path,
    args: &[&str],
    input: &[u8],
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>> {
    if Instant::now() >= deadline {
        return Err(Error::State);
    }
    let mut child = Command::new("/usr/bin/git")
        .current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env(
            "GIT_CEILING_DIRECTORIES",
            path.parent().ok_or(Error::State)?,
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "--no-optional-locks",
            "--no-lazy-fetch",
            "--no-replace-objects",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.bigFileThreshold=256k",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Error::State)?;
    let result = (|| -> std::io::Result<Vec<u8>> {
        // Only cat-file gets stdin, at most MAX_FILES object ids.
        let mut stdin = child.stdin.take().unwrap();
        sys::fcntl_setfl(&stdin, OFlags::NONBLOCK)?;
        stdin.write_all(input)?;
        drop(stdin);
        let stdout = child.stdout.take().unwrap();
        sys::fcntl_setfl(&stdout, OFlags::NONBLOCK)?;
        let mut pipe = stdout.take(limit as u64 + 1);
        let mut output = Vec::new();
        while Instant::now() < deadline {
            match pipe.read_to_end(&mut output) {
                Ok(_) if output.len() > limit => break,
                Ok(_) => {
                    if let Some(status) = child.try_wait()? {
                        if status.success() {
                            return Ok(output);
                        }
                        break;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Err(std::io::Error::other("Git read failed"))
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result.map_err(|_| Error::Conflict)
}

// All probes share a deadline. None check files out, consult clean/smudge
// filters, run a diff driver or update the index in the source repository.
struct Repo<'a> {
    root: &'a Path,
    deadline: Instant,
}

impl Repo<'_> {
    fn git(&self, args: &[&str], input: &[u8], limit: usize) -> Result<String> {
        String::from_utf8(run_git(self.root, args, input, limit, self.deadline)?)
            .map_err(|_| Error::Invalid("project text"))
    }

    fn identity(&self) -> Result<(PathBuf, PathBuf, String)> {
        let (git_dir, common_dir) = metadata_dirs(self.root)?;
        let output = self.git(
            &[
                "rev-parse",
                "--show-toplevel",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
                "--verify",
                "HEAD^{commit}",
            ],
            &[],
            32 * 1024,
        )?;
        let mut lines = output.split_terminator('\n');
        for expected in [self.root, &git_dir, &common_dir] {
            let actual = lines.next().ok_or(Error::Conflict)?;
            if expected.to_str() != Some(actual) {
                return Err(Error::Conflict);
            }
        }
        let head = lines.next().ok_or(Error::Conflict)?;
        if !valid_oid(head) || lines.next().is_some() {
            return Err(Error::Conflict);
        }
        Ok((git_dir, common_dir, head.into()))
    }

    fn entries<'a>(&self, mut args: Vec<&'a str>, paths: &'a BTreeSet<String>) -> Result<String> {
        args.push("--");
        args.extend(paths.iter().map(String::as_str));
        self.git(&args, &[], MAX_FILES * (1024 + 80))
    }
}

// Resolve a regular, bounded Git pointer relative to its own directory.
fn pointer(file: &Path, prefix: &str) -> Result<PathBuf> {
    let flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let input = File::from(sys::open(file, flags, Mode::empty()).map_err(|_| Error::Conflict)?);
    let meta = input.metadata().map_err(|_| Error::Conflict)?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > 8192 {
        return Err(Error::Conflict);
    }
    let mut line = String::new();
    input
        .take(8193)
        .read_to_string(&mut line)
        .map_err(|_| Error::Conflict)?;
    let target = line
        .trim_end_matches(['\n', '\r'])
        .strip_prefix(prefix)
        .ok_or(Error::Conflict)?;
    if line.len() as u64 != meta.len() || target.is_empty() || target.chars().any(char::is_control)
    {
        return Err(Error::Conflict);
    }
    file.parent()
        .ok_or(Error::Conflict)?
        .join(target)
        .canonicalize()
        .map_err(|_| Error::Conflict)
}

// Reject separate gitdirs, submodule pointers and alternate object stores
// before invoking Git. A linked worktree must also identify this checkout
// from its admin directory. Local config, refs and Git objects remain trusted.
fn metadata_dirs(root: &Path) -> Result<(PathBuf, PathBuf)> {
    let dot = root.join(".git");
    let meta = dot.symlink_metadata().map_err(|_| Error::Conflict)?;
    let (git, common) = if meta.is_dir() {
        (dot.clone(), dot)
    } else if meta.is_file() {
        let git = pointer(&dot, "gitdir: ")?;
        let common = pointer(&git.join("commondir"), "")?;
        if git.parent() != Some(common.join("worktrees").as_path())
            || pointer(&git.join("gitdir"), "")? != dot
            || root.starts_with(&common)
            || common.starts_with(root)
        {
            return Err(Error::Conflict);
        }
        (git, common)
    } else {
        return Err(Error::Invalid("project root"));
    };
    for path in ["objects", "objects/info", "objects/pack"] {
        match common.join(path).symlink_metadata() {
            Ok(m) if m.is_dir() => {}
            Err(e) if path != "objects" && e.kind() == ErrorKind::NotFound => {}
            _ => return Err(Error::Conflict),
        }
    }
    for path in [
        "commondir",
        "objects/info/alternates",
        "objects/info/http-alternates",
    ] {
        if !matches!(common.join(path).symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound)
        {
            return Err(Error::Conflict);
        }
    }
    Ok((git, common))
}

fn valid_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// Open each path component relative to its already-opened parent.
// Never let a changed directory redirect a later read through a symlink.
fn verify_disk(root: &Path, path: &str, text: &str, executable: bool) -> Result<()> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut dir =
        sys::open(root, flags | OFlags::DIRECTORY, Mode::empty()).map_err(|_| Error::Conflict)?;
    let mut components = path.split('/');
    let name = components.next_back().ok_or(Error::Conflict)?;
    for part in components {
        dir = sys::openat(&dir, part, flags | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| Error::Conflict)?;
    }
    let fd = sys::openat(dir, name, flags | OFlags::NOCTTY, Mode::empty())
        .map_err(|_| Error::Conflict)?;
    #[cfg(target_vendor = "apple")]
    if sys::getpath(&fd).map_err(|_| Error::Conflict)?.as_bytes()
        != root.join(path).as_os_str().as_encoded_bytes()
    {
        return Err(Error::Conflict);
    }
    let file = File::from(fd);
    let meta = file.metadata().map_err(|_| Error::Conflict)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.len() != text.len() as u64
        || (meta.mode() & 0o100 != 0) != executable
    {
        return Err(Error::Conflict);
    }
    let mut bytes = Vec::new();
    file.take(meta.len() + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Conflict)?;
    if bytes != text.as_bytes() {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) fn capture(root: &Path, paths: &BTreeSet<String>) -> Result<SnapshotFiles> {
    if paths.is_empty() || paths.len() > MAX_FILES || !paths.iter().all(|s| valid_path(s)) {
        return Err(Error::Invalid("project files"));
    }
    if !root.is_absolute()
        || !root
            .symlink_metadata()
            .map_err(|_| Error::Conflict)?
            .is_dir()
    {
        return Err(Error::Invalid("project root"));
    }
    let root = root.canonicalize().map_err(|_| Error::Conflict)?;
    let repo = Repo {
        root: &root,
        deadline: Instant::now() + Duration::from_secs(10),
    };
    let identity = repo.identity()?;
    let (_, _, head) = &identity;
    // Use the native -z format. Git's custom %(path) quotes some
    // filenames (including Chinese names) even with -z.
    let tree = repo.entries(vec!["ls-tree", "-z", head], paths)?;
    let mut expected_index = String::new();
    let mut entries = tree.split_terminator('\0');
    let mut objects = Vec::new();
    let mut query = String::new();
    for path in paths {
        let (meta, name) = entries
            .next()
            .and_then(|s| s.split_once('\t'))
            .ok_or(Error::Conflict)?;
        let (mode, oid) = meta.split_once(" blob ").ok_or(Error::Conflict)?;
        if path != name || !valid_oid(oid) || !matches!(mode, "100644" | "100755") {
            return Err(Error::Conflict);
        }
        expected_index.push_str(&format!("{mode} {oid} 0\t{path}\0"));
        query.push_str(oid);
        query.push('\n');
        objects.push((path, oid, mode == "100755"));
    }
    if entries.next().is_some() {
        return Err(Error::Conflict);
    }

    // Require exact stage-zero records both before and after reading.
    let check_index = || {
        if repo.entries(vec!["ls-files", "--stage", "-z"], paths)? != expected_index {
            return Err(Error::Conflict);
        }
        Ok(())
    };
    check_index()?;
    let blobs = repo.git(
        &["cat-file", "--batch"],
        query.as_bytes(),
        MAX_TOTAL + MAX_FILES * 96,
    )?;
    let mut rest = blobs.as_str();
    let mut files = BTreeMap::new();
    let mut total = 0;
    for (path, oid, executable) in objects {
        let (header, body) = rest.split_once('\n').ok_or(Error::Conflict)?;
        let len = header
            .strip_prefix(oid)
            .and_then(|s| s.strip_prefix(" blob "))
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or(Error::Conflict)?;
        if len > MAX_FILE || total + len > MAX_TOTAL {
            return Err(Error::Invalid("project size"));
        }
        total += len;
        let (text, tail) = body.split_at_checked(len).ok_or(Error::Conflict)?;
        rest = tail.strip_prefix('\n').ok_or(Error::Conflict)?;
        if text.contains('\0') {
            return Err(Error::Invalid("project text"));
        }
        verify_disk(&root, path, text, executable)?;
        files.insert(path.clone(), (text.to_owned(), executable));
    }
    check_index()?;
    if !rest.is_empty() || repo.identity()? != identity {
        return Err(Error::Conflict);
    }
    let (git_dir, common_dir, head) = identity;
    Ok(SnapshotFiles {
        root,
        git_dir,
        common_dir,
        head,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    use tempfile::TempDir;

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.parent().unwrap())
            .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn repo() -> (TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        git(&root, &["init", "-q", "--template="]);
        fs::write(root.join("src/example"), "v1\n").unwrap();
        fs::write(root.join("src/任务 1"), "中文\n\n").unwrap();
        fs::set_permissions(root.join("src/任务 1"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(root.join("--help"), "").unwrap();
        fs::write(root.join("file[0]"), "literal").unwrap();
        fs::write(root.join("file0"), "not selected").unwrap();
        fs::write(root.join(".gitattributes"), "src/example filter=trap").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "base"]);
        (temp, root)
    }

    fn selected(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().copied().map(String::from).collect()
    }

    #[test]
    fn permits_only_literal_selected_blobs_and_leaves_dirty_siblings_and_index_alone() {
        let (_temp, root) = repo();
        fs::write(root.join("file0"), "unrelated").unwrap();
        git(&root, &["add", "file0"]);
        fs::write(root.join("file0"), "edited again").unwrap();
        fs::write(root.join("untracked"), "private").unwrap();
        git(&root, &["config", "filter.trap.clean", "touch trap; cat"]);
        git(&root, &["config", "filter.trap.smudge", "touch trap; cat"]);
        git(&root, &["config", "core.fsmonitor", "touch trap"]);
        let index = fs::read(root.join(".git/index")).unwrap();
        let files = selected(&["src/任务 1", "--help", "src/example", "file[0]"]);
        let data = capture(&root, &files).unwrap();
        assert_eq!(data.root, root);
        assert_eq!(data.head, git(&root, &["rev-parse", "HEAD"]));
        assert_eq!(
            data.files,
            BTreeMap::from([
                ("src/example".into(), ("v1\n".into(), false)),
                ("src/任务 1".into(), ("中文\n\n".into(), true)),
                ("--help".into(), ("".into(), false)),
                ("file[0]".into(), ("literal".into(), false)),
            ])
        );
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(
            fs::read_to_string(root.join("file0")).unwrap(),
            "edited again"
        );
        assert!(!root.join("trap").exists());
        assert!(capture(&root, &selected(&["untracked"])).is_err());
        assert!(capture(&root, &selected(&["src"])).is_err());
    }

    #[test]
    fn linked_worktree_uses_its_own_head_and_index() {
        let (_temp, root) = repo();
        git(
            &root,
            &["worktree", "add", "-q", "--detach", "../linked", "HEAD"],
        );
        let linked = root.parent().unwrap().join("linked");
        let files = selected(&["src/example"]);
        fs::write(root.join("src/example"), "v2").unwrap();
        git(&root, &["commit", "-qam", "second"]);
        let first = capture(&linked, &files).unwrap();
        let second = capture(&root, &files).unwrap();
        assert_eq!(first.git_dir, root.join(".git/worktrees/linked"));
        assert_eq!(second.git_dir, root.join(".git"));
        assert_eq!(first.common_dir, second.git_dir);
        assert_eq!(second.common_dir, second.git_dir);
        assert_ne!(first.head, second.head);
        assert_eq!(first.files["src/example"].0, "v1\n");
        assert_eq!(second.files["src/example"].0, "v2");
        git(&linked, &["mv", "src/example", "moved"]);
        assert!(capture(&linked, &files).is_err());
        assert!(capture(&linked, &selected(&["moved"])).is_err());
        assert!(capture(&root, &files).is_ok());
    }

    #[test]
    fn linked_metadata_must_point_back_and_cannot_borrow_another_object_store() {
        let (_temp, root) = repo();
        git(
            &root,
            &["worktree", "add", "-q", "--detach", "../linked", "HEAD"],
        );
        let linked = root.parent().unwrap().join("linked");
        let files = selected(&["src/example"]);
        let admin = root.join(".git/worktrees/linked");
        fs::write(
            linked.join(".git"),
            "gitdir: ../project/.git/worktrees/linked\n",
        )
        .unwrap();
        fs::write(admin.join("gitdir"), "../../../../linked/.git\n").unwrap();
        assert_eq!(capture(&linked, &files).unwrap().git_dir, admin);

        let alternate = root.join(".git/objects/info/alternates");
        fs::write(&alternate, "../other\n").unwrap();
        assert!(capture(&root, &files).is_err());
        assert!(capture(&linked, &files).is_err());
        fs::remove_file(&alternate).unwrap();
        let objects = root.join(".git/objects");
        let redirected = root.join(".git/redirected");
        fs::rename(&objects, &redirected).unwrap();
        symlink(&redirected, &objects).unwrap();
        assert!(capture(&linked, &files).is_err());
        fs::remove_file(&objects).unwrap();
        fs::rename(&redirected, &objects).unwrap();
        fs::write(admin.join("gitdir"), "../../../../project/.git\n").unwrap();
        assert!(capture(&linked, &files).is_err());
        fs::write(linked.join(".git"), "gitdir: ../project/.git\n").unwrap();
        assert!(capture(&linked, &files).is_err());
    }

    #[test]
    fn refuses_selected_byte_mode_and_index_only_drift_even_if_git_ignores_changes() {
        let (_temp, root) = repo();
        let path = root.join("src/example");
        let files = selected(&["src/example"]);
        git(&root, &["config", "core.filemode", "false"]);
        git(
            &root,
            &["update-index", "--assume-unchanged", "src/example"],
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(capture(&root, &files).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&path, "v2\n").unwrap();
        assert!(capture(&root, &files).is_err());
        git(
            &root,
            &["update-index", "--no-assume-unchanged", "src/example"],
        );
        git(&root, &["add", "src/example"]);
        fs::write(path, "v1\n").unwrap();
        assert!(capture(&root, &files).is_err());
    }

    #[test]
    fn rejects_symlink_parents_file_aliases_and_gitlinks() {
        let (_temp, root) = repo();
        let file = root.join("src/example");
        let files = selected(&["src/example"]);
        let actual = root.join("actual");
        fs::rename(&file, &actual).unwrap();
        symlink(&actual, &file).unwrap();
        assert!(capture(&root, &files).is_err());
        fs::remove_file(&file).unwrap();
        fs::hard_link(&actual, &file).unwrap();
        assert!(capture(&root, &files).is_err());
        fs::remove_file(&actual).unwrap();
        fs::rename(root.join("src"), root.join("other")).unwrap();
        symlink(root.join("other"), root.join("src")).unwrap();
        assert!(capture(&root, &files).is_err());
        let head = git(&root, &["rev-parse", "HEAD"]);
        git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{head},module"),
            ],
        );
        git(&root, &["commit", "-qm", "submodule"]);
        assert!(capture(&root, &selected(&["module"])).is_err());
    }

    #[test]
    fn refuses_binary_and_oversized_blobs_and_limits_total_bytes() {
        let (_temp, root) = repo();
        fs::write(root.join("binary"), b"text\0binary").unwrap();
        fs::write(root.join("invalid"), [0xff]).unwrap();
        fs::write(root.join("oversized"), vec![b'x'; MAX_FILE + 1]).unwrap();
        let large = selected(&["a", "b", "c", "d"]);
        for file in &large {
            fs::write(root.join(file), vec![b'x'; MAX_FILE]).unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "more"]);
        for file in ["binary", "invalid", "oversized"] {
            assert!(capture(&root, &selected(&[file])).is_err());
        }
        assert!(capture(&root, &large).is_ok());
        let mut too_many = large;
        too_many.insert("src/example".into());
        assert!(capture(&root, &too_many).is_err());
    }

    #[test]
    fn rejects_ambiguous_names_and_unsafe_path_components() {
        for name in [
            "",
            ".",
            "..",
            "/etc",
            "a/",
            "./a",
            "a/../b",
            "a//b",
            "a\\b",
            "a\0b",
            "a\nb",
            ":(glob)*",
            "a/.GiT/index",
            ".git./x",
            ".git /x",
            "git~1/x",
            ".g\u{200c}it",
            "sub/.gitattributes",
            ".GITMODULES",
            &"x".repeat(256),
        ] {
            assert!(!valid_path(name), "{name:?}");
        }
        for name in [
            "中文/a b.md",
            ".gitignore",
            "file[0]",
            "--help",
            "src/app.rs",
        ] {
            assert!(valid_path(name), "{name:?}");
        }
    }
}
