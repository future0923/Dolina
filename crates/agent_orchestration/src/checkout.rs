//! Private two-tree repository. The source repository is never a Git remote
//! or an alternate object store. This directory must remain host-exclusive
//! throughout each operation, including recovery. No worker receives its path.
//! Crash or drift leaves the directory for reconciliation, never a forced reset.
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat, unlinkat};
use sha2::{Digest, Sha256};

use crate::{
    Error, Result,
    project_source::{MAX_FILE, MAX_FILES, MAX_TOTAL, run_git, valid_path},
};

pub(crate) type Files = BTreeMap<String, (String, bool)>;

pub(crate) fn workdir(dir: &Path) -> PathBuf {
    dir.join("work")
}

fn validate(files: &Files) -> Result<()> {
    if files.is_empty()
        || files.len() > MAX_FILES
        || files.iter().any(|(name, (text, _))| {
            !valid_path(name) || text.len() > MAX_FILE || text.contains('\0')
        })
        || files.values().map(|(s, _)| s.len()).sum::<usize>() > MAX_TOTAL
    {
        return Err(Error::Invalid("checkout selection"));
    }
    Ok(())
}

const TREE_BUDGET: u64 = (16 * MAX_TOTAL) as u64;

fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = vec![
        "-c",
        "gc.auto=0",
        "-c",
        "diff.autoRefreshIndex=false",
        "-c",
        "user.name=Peregrine",
        "-c",
        "user.email=checkout@invalid",
    ];
    command.extend_from_slice(args);
    run_git(
        path,
        &command,
        &[],
        8 * MAX_TOTAL,
        Instant::now() + Duration::from_secs(10),
    )
}

// Seal the directory and every entry, including ignored files, empty
// directories, .git pointers, refs, reflogs, objects, config and both indexes.
// Read from pinned descriptors so a link cannot redirect reads or writes.
#[derive(PartialEq, Eq)]
struct Entry {
    device: u64,
    inode: u64,
    mode: u32,
    owner: (u32, u32),
    digest: Option<[u8; 32]>,
}

type Tree = BTreeMap<PathBuf, Entry>;

fn entry(file: &mut File, budget: &mut u64) -> Result<Entry> {
    let meta = file.metadata()?;
    let digest = if meta.is_dir() {
        None
    } else {
        if !meta.is_file() || meta.nlink() != 1 || meta.len() > *budget {
            return Err(Error::Conflict);
        }
        let mut data = Vec::new();
        file.take(meta.len() + 1).read_to_end(&mut data)?;
        if data.len() as u64 != meta.len() {
            return Err(Error::Conflict);
        }
        *budget -= meta.len();
        Some(Sha256::digest(data).into())
    };
    Ok(Entry {
        device: meta.dev(),
        inode: meta.ino(),
        mode: meta.mode(),
        owner: (meta.uid(), meta.gid()),
        digest,
    })
}

fn open(parent: &File, name: &Path, access: OFlags) -> Result<File> {
    let flags = access | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    Ok(openat(parent, name, flags, Mode::empty())
        .map_err(std::io::Error::from)?
        .into())
}

fn directory(root: &File, relative: &Path) -> Result<File> {
    let mut dir = root.try_clone()?;
    for name in relative {
        dir = open(&dir, name.as_ref(), OFlags::DIRECTORY | OFlags::RDONLY)?;
    }
    Ok(dir)
}

fn inventory(root: &mut File) -> Result<Tree> {
    let mut budget = TREE_BUDGET;
    let mut tree = Tree::from([(PathBuf::new(), entry(root, &mut budget)?)]);
    let mut dirs = vec![PathBuf::new()];
    while let Some(path) = dirs.pop() {
        let dir = directory(root, &path)?;
        for item in Dir::read_from(&dir).map_err(std::io::Error::from)? {
            let item = item.map_err(std::io::Error::from)?;
            let name = item.file_name().to_str().map_err(|_| Error::Conflict)?;
            if matches!(name, "." | "..") {
                continue;
            }
            let child = path.join(name);
            if tree.len() >= 16384 || child.as_os_str().len() > 2048 {
                return Err(Error::Conflict);
            }
            let stat =
                statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(std::io::Error::from)?;
            let access = match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => OFlags::RDONLY | OFlags::DIRECTORY,
                FileType::RegularFile => OFlags::RDONLY,
                _ => return Err(Error::Conflict),
            };
            let mut file = open(&dir, Path::new(name), access)?;
            let info = entry(&mut file, &mut budget)?;
            if info.digest.is_none() {
                dirs.push(child.clone());
            }
            if tree.insert(child, info).is_some() {
                return Err(Error::Conflict);
            }
        }
    }
    Ok(tree)
}

struct Verified {
    root: File,
    tree: Tree,
    seal: String,
}

fn verify(dir: &Path, head: &str, base: &Files, expected: &Files) -> Result<Verified> {
    validate(base)?;
    validate(expected)?;
    if head.len() != 40
        || !head.bytes().all(|b| b.is_ascii_hexdigit())
        || base.len() != expected.len()
    {
        return Err(Error::Conflict);
    }
    let mut root = fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW).bits() as i32)
        .open(dir)?;
    let tree = inventory(&mut root)?;
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&(dir.canonicalize()?, head))?);
    for (name, (original, executable)) in base {
        let (value, mode) = expected.get(name).ok_or(Error::Conflict)?;
        if executable != mode {
            return Err(Error::Conflict);
        }
        for (directory, content) in [("base", original), ("work", value)] {
            let item = tree
                .get(&Path::new(directory).join(name))
                .ok_or(Error::Conflict)?;
            if item.digest != Some(Sha256::digest(content).into())
                || (item.mode & 0o111 != 0) != *mode
            {
                return Err(Error::Conflict);
            }
        }
    }
    // The text of each editable file is verified against the requested phase
    // above. Its identity is sealed even when its contents may change.
    for (path, item) in &tree {
        let editable = path
            .strip_prefix("work")
            .ok()
            .and_then(Path::to_str)
            .is_some_and(|name| base.contains_key(name));
        hash.update(serde_json::to_vec(&(
            path,
            item.device,
            item.inode,
            item.mode,
            item.owner,
            (!editable).then_some(item.digest),
        ))?);
    }
    let seal = format!("{head}:{:x}", hash.finalize());
    Ok(Verified { root, tree, seal })
}

pub(crate) fn create(dir: &Path, base: &Files) -> Result<String> {
    validate(base)?;
    fs::DirBuilder::new().mode(0o700).create(dir)?;
    let source = dir.join("base");
    fs::create_dir(&source)?;
    for (name, (text, executable)) in base {
        let path = source.join(name);
        fs::create_dir_all(path.parent().ok_or(Error::State)?)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if *executable { 0o755 } else { 0o644 })
            .open(path)?;
        file.write_all(text.as_bytes())?;
    }
    // Defend against filesystem-specific aliases for Git metadata before
    // asking Git to initialize or interpret the new directory.
    if source.join(".git").try_exists()? {
        return Err(Error::Conflict);
    }
    git(&source, &["init", "--template=", "--initial-branch=base"])?;
    // Existing tracked files can be matched by the selected .gitignore.
    // Populate the new index by exact name, never by scanning for additions.
    let mut add = vec!["update-index", "--add", "--"];
    add.extend(base.keys().map(String::as_str));
    git(&source, &add)?;
    git(
        &source,
        &["commit", "--no-gpg-sign", "-m", "Selected files"],
    )?;
    git(&source, &["worktree", "add", "--detach", "../work", "HEAD"])?;
    let work = workdir(dir);
    // Clear the stat cache. A same-length edit within the filesystem clock
    // resolution must still be compared byte for byte on subsequent diffs.
    git(&work, &["read-tree", "--empty"])?;
    git(&work, &["read-tree", "HEAD"])?;
    let head = String::from_utf8(git(&work, &["rev-parse", "HEAD"])?).map_err(|_| Error::State)?;
    Ok(verify(dir, head.trim(), base, base)?.seal)
}

fn checked(dir: &Path, seal: &str, base: &Files, expected: &Files) -> Result<Verified> {
    let (head, _) = seal.split_once(':').ok_or(Error::Conflict)?;
    let verified = verify(dir, head, base, expected)?;
    if seal != verified.seal {
        return Err(Error::Conflict);
    }
    Ok(verified)
}

pub(crate) fn replace(dir: &Path, seal: &str, base: &Files, expected: &Files) -> Result<()> {
    validate(expected)?;
    if base == expected
        || !base
            .iter()
            .map(|(p, (_, x))| (p, x))
            .eq(expected.iter().map(|(p, (_, x))| (p, x)))
    {
        return Err(Error::Invalid("checkout replacement"));
    }
    let current = checked(dir, seal, base, base)?;
    let mut budget = MAX_TOTAL as u64;
    for (name, (value, _)) in expected {
        if value == &base[name].0 {
            continue;
        }
        let path = Path::new("work").join(name);
        let parent = directory(&current.root, path.parent().ok_or(Error::State)?)?;
        let file = Path::new(path.file_name().ok_or(Error::State)?);
        let mut target = open(&parent, file, OFlags::RDWR)?;
        if entry(&mut target, &mut budget)? != current.tree[&path] {
            return Err(Error::Conflict);
        }
        target.rewind()?;
        target.write_all(value.as_bytes())?;
        target.set_len(value.len() as u64)?;
        target.sync_data()?;
    }
    checked(dir, seal, base, expected)?;
    Ok(())
}

pub(crate) fn inspect(dir: &Path, seal: &str, base: &Files, expected: &Files) -> Result<Vec<u8>> {
    checked(dir, seal, base, expected)?;
    let diff = git(
        &workdir(dir),
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
            "--no-color",
            "--text",
            "HEAD",
            "--",
        ],
    )?;
    checked(dir, seal, base, expected)?;
    if diff.is_empty() != (base == expected) {
        return Err(Error::Conflict);
    }
    Ok(diff)
}

pub(crate) fn retire(dir: &Path, seal: &str, base: &Files, expected: &Files) -> Result<()> {
    let current = checked(dir, seal, base, expected)?;
    // Delete exactly the verified entries, children first. A newly appearing
    // file can block rmdir but is never picked up by recursive deletion.
    let mut budget = TREE_BUDGET;
    for (path, prior) in current.tree.iter().rev() {
        let Some(name) = path.file_name() else {
            continue;
        };
        let parent = directory(&current.root, path.parent().ok_or(Error::State)?)?;
        let mut file = open(&parent, Path::new(name), OFlags::RDONLY)?;
        if &entry(&mut file, &mut budget)? != prior {
            return Err(Error::Conflict);
        }
        let flags = if prior.digest.is_none() {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        unlinkat(&parent, name, flags).map_err(std::io::Error::from)?;
    }
    let root = dir.symlink_metadata()?;
    let original = current.root.metadata()?;
    if root.dev() != original.dev() || root.ino() != original.ino() {
        return Err(Error::Conflict);
    }
    fs::remove_dir(dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    struct Fixture {
        tmp: TempDir,
        dir: PathBuf,
        seal: String,
        base: Files,
        edits: Files,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("private");
            let base = Files::from([
                ("src/main.rs".into(), ("value 1\n".into(), false)),
                ("测试 脚本".into(), ("echo ok\n".into(), true)),
                (".gitignore".into(), ("*.log\nsrc/\n".into(), false)),
            ]);
            let seal = create(&dir, &base).unwrap();
            let mut edits = base.clone();
            edits.get_mut("src/main.rs").unwrap().0 = "value 2\n".into();
            Self {
                tmp,
                dir,
                seal,
                base,
                edits,
            }
        }
        fn blocked(&self) {
            assert!(inspect(&self.dir, &self.seal, &self.base, &self.base).is_err());
            assert!(replace(&self.dir, &self.seal, &self.base, &self.edits).is_err());
            assert!(retire(&self.dir, &self.seal, &self.base, &self.base).is_err());
            assert!(self.dir.join("base/.git").exists());
        }
    }

    #[test]
    fn private_detached_tree_exports_only_expected_changes() {
        let f = Fixture::new();
        let dir = &f.dir;
        let work = workdir(dir);
        assert_eq!(
            git(&work, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
            b"HEAD\n"
        );
        assert!(git(&work, &["remote"]).unwrap().is_empty());
        assert!(inspect(dir, &f.seal, &f.base, &f.base).unwrap().is_empty());
        assert!(create(dir, &f.base).is_err());
        assert!(retire(dir, f.seal.split(':').next().unwrap(), &f.base, &f.base).is_err());
        let mut edited = f.edits;
        edited.get_mut("测试 脚本").unwrap().0.clear();
        replace(dir, &f.seal, &f.base, &edited).unwrap();
        assert!(replace(dir, &f.seal, &f.base, &edited).is_err());
        let diff = String::from_utf8(inspect(dir, &f.seal, &f.base, &edited).unwrap()).unwrap();
        assert!(diff.contains("-value 1\n+value 2\n"));
        assert!(diff.contains("-echo ok\n"));
        assert!(!diff.contains(".gitignore"));
        assert_eq!(
            fs::read(dir.join("base/src/main.rs")).unwrap(),
            b"value 1\n"
        );
        assert!(retire(dir, &f.seal, &f.base, &f.base).is_err());
        retire(dir, &f.seal, &f.base, &edited).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn ignored_files_and_unapproved_edits_are_preserved() {
        let f = Fixture::new();
        let work = workdir(&f.dir);
        let extra = work.join("secret.log");
        fs::write(&extra, "keep").unwrap();
        f.blocked();
        assert_eq!(fs::read(&extra).unwrap(), b"keep");
        fs::remove_file(extra).unwrap();
        let file = work.join("src/main.rs");
        fs::write(&file, "unapproved").unwrap();
        f.blocked();
        assert_eq!(fs::read(file).unwrap(), b"unapproved");
    }

    #[test]
    fn stage_or_commit_drift_blocks_cleanup_even_with_original_bytes() {
        let f = Fixture::new();
        let work = workdir(&f.dir);
        let file = work.join("src/main.rs");
        fs::write(&file, "staged only").unwrap();
        git(&work, &["update-index", "--", "src/main.rs"]).unwrap();
        fs::write(&file, "value 1\n").unwrap();
        f.blocked();
        git(&work, &["commit", "-m", "unapproved"]).unwrap();
        git(&work, &["update-index", "--", "src/main.rs"]).unwrap();
        git(&work, &["commit", "-m", "same bytes as baseline"]).unwrap();
        f.blocked();

        let fresh = Fixture::new();
        git(&workdir(&fresh.dir), &["branch", "new-history"]).unwrap();
        fresh.blocked();
    }

    #[test]
    fn directory_substitution_hardlinks_and_metadata_links_never_followed() {
        let f = Fixture::new();
        let work = workdir(&f.dir);
        let file = work.join("src/main.rs");
        let outside = f.tmp.path().join("outside");
        fs::hard_link(&file, &outside).unwrap();
        f.blocked();
        assert_eq!(fs::read(&outside).unwrap(), b"value 1\n");
        fs::remove_file(outside).unwrap();
        let saved = f.tmp.path().join("saved");
        fs::rename(work.join("src"), &saved).unwrap();
        symlink(&saved, work.join("src")).unwrap();
        f.blocked();
        fs::remove_file(work.join("src")).unwrap();
        fs::rename(saved, work.join("src")).unwrap();
        let pointer = work.join(".git");
        let other = f.tmp.path().join("pointer");
        fs::rename(&pointer, &other).unwrap();
        symlink(&other, &pointer).unwrap();
        f.blocked();
        fs::remove_file(&pointer).unwrap();
        fs::copy(&other, &pointer).unwrap();
        f.blocked(); // same bytes, different inode
    }

    #[test]
    fn seals_are_bound_to_their_checkout_and_path() {
        let a = Fixture::new();
        let b = Fixture::new();
        assert!(retire(&a.dir, &b.seal, &a.base, &a.base).is_err());
        let moved = a.tmp.path().join("moved");
        fs::rename(&a.dir, &moved).unwrap();
        assert!(retire(&moved, &a.seal, &a.base, &a.base).is_err());
        symlink(&moved, &a.dir).unwrap();
        assert!(retire(&a.dir, &a.seal, &a.base, &a.base).is_err());
        assert_eq!(
            fs::read(moved.join("work/src/main.rs")).unwrap(),
            b"value 1\n"
        );
        retire(&b.dir, &b.seal, &b.base, &b.base).unwrap();
    }

    #[test]
    fn replacement_cannot_expand_the_file_set_or_change_permissions() {
        let f = Fixture::new();
        for (name, value, executable) in [
            ("../outside", "out", false),
            ("new", "out", false),
            ("src/main.rs", "edit", true),
            ("src/main.rs", "binary\0", false),
        ] {
            let mut invalid = f.edits.clone();
            invalid.insert(name.into(), (value.into(), executable));
            assert!(replace(&f.dir, &f.seal, &f.base, &invalid).is_err());
        }
        retire(&f.dir, &f.seal, &f.base, &f.base).unwrap();
        assert_eq!(fs::read_dir(f.tmp.path()).unwrap().count(), 0);
    }
}
