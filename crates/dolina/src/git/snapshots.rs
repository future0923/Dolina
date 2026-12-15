use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};

use super::{Changes, FileDiff, git, output, parse_diff, run};

#[derive(Clone)]
pub(crate) struct Snapshots {
    root: PathBuf,
    objects: PathBuf,
    alternate: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    mode: String,
    object: String,
}

pub(crate) struct RevertResult {
    pub applied: Vec<FileDiff>,
    pub skipped: Vec<String>,
}

impl Entry {
    fn present(&self) -> bool {
        self.mode != "000000"
    }
}

impl Snapshots {
    pub fn open(cwd: &Path, directory: &Path) -> Result<Self, String> {
        super::worktree::validate(cwd)?;
        let root = PathBuf::from(run(cwd, &["rev-parse", "--show-toplevel"])?.trim_end());
        let alternate = run(
            &root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?;
        let alternate = alternate
            .trim_end()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let objects = directory.join("objects");
        fs::create_dir_all(&objects).map_err(|error| error.to_string())?;
        Ok(Self {
            root,
            objects,
            alternate: format!("\"{alternate}\""),
        })
    }

    fn command(&self) -> Command {
        let mut command = git(&self.root);
        command
            .env("GIT_OBJECT_DIRECTORY", &self.objects)
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.alternate)
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.splitIndex=false",
            ]);
        command
    }

    pub fn capture(&self) -> Result<String, String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let command = || {
            let mut command = self.command();
            command.env("GIT_INDEX_FILE", temp.path().join("index"));
            command
        };
        match self.head().as_deref() {
            Some(head) => output(command().args(["read-tree", head]))?,
            None => output(command().args(["read-tree", "--empty"]))?,
        };
        output(command().args(["add", "-A", "--", "."]))?;
        Ok(output(command().arg("write-tree"))?.trim().into())
    }

    pub fn head(&self) -> Option<String> {
        run(&self.root, &["rev-parse", "--verify", "HEAD"])
            .ok()
            .map(|head| head.trim().into())
    }

    pub fn diff(&self, before: &str, after: &str) -> Result<Changes, String> {
        let mut diff = self.command();
        diff.args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--full-index",
            "-U3",
            before,
            after,
            "--",
        ]);
        let mut files = parse_diff(&output(&mut diff)?);
        if files.iter().any(|file| {
            file.header.lines().next()
                != Some(&format!("diff --git a/{} b/{}", file.path, file.path))
        }) {
            let paths = output(self.command().args([
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                before,
                after,
                "--",
            ]))?;
            if paths.split_terminator('\0').count() != files.len() {
                return Err("Git 返回的文件路径数与差异不一致".into());
            }
            for (file, path) in files.iter_mut().zip(paths.split_terminator('\0')) {
                file.path = path.into();
            }
        }
        Ok(Changes {
            files,
            staged_files: 0,
        })
    }

    pub fn path_changes(
        &self,
        before: &str,
        after: &str,
    ) -> Result<Vec<(String, Entry, Entry)>, String> {
        let raw = output(self.command().args([
            "diff",
            "--raw",
            "--no-ext-diff",
            "--no-renames",
            "--no-abbrev",
            "-z",
            before,
            after,
            "--",
        ]))?;
        let mut records = raw.split_terminator('\0');
        let mut paths = Vec::new();
        while let Some(change) = records.next() {
            let mut fields = change.trim_start_matches(':').split_whitespace();
            let (Some(old_mode), Some(new_mode), Some(old_object), Some(new_object), Some(path)) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                records.next(),
            ) else {
                return Err("Git 返回了不完整的路径差异".into());
            };
            paths.push((
                path.into(),
                Entry {
                    mode: old_mode.into(),
                    object: old_object.into(),
                },
                Entry {
                    mode: new_mode.into(),
                    object: new_object.into(),
                },
            ));
        }
        Ok(paths)
    }

    pub fn tree<'a>(
        &self,
        files: impl Iterator<Item = (&'a str, &'a Entry)>,
    ) -> Result<String, String> {
        let temporary = tempfile::tempdir().map_err(|err| err.to_string())?;
        let index = temporary.path().join("index");
        let command = || {
            let mut command = self.command();
            command.env("GIT_INDEX_FILE", &index);
            command
        };
        output(command().args(["read-tree", "--empty"]))?;
        let mut child = command()
            .args(["update-index", "-z", "--index-info"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| err.to_string())?;
        let mut stdin = child.stdin.take().ok_or("无法写入临时 Git 索引")?;
        let write = files
            .filter(|(_, entry)| entry.present())
            .try_for_each(|(path, entry)| {
                write!(stdin, "{} {}\t{path}\0", entry.mode, entry.object)
            });
        drop(stdin);
        let result = child.wait_with_output().map_err(|err| err.to_string())?;
        if !result.status.success() {
            return Err(String::from_utf8_lossy(&result.stderr).trim().into());
        }
        write.map_err(|err| err.to_string())?;
        Ok(output(command().arg("write-tree"))?.trim().into())
    }

    pub fn against_main(&self) -> Result<Changes, String> {
        let base = run(&self.root, &["merge-base", "HEAD", "main"])?;
        self.diff(base.trim(), &self.capture()?)
    }

    pub fn revert(
        &self,
        files: &[FileDiff],
        reverse: bool,
        expected_head: Option<&str>,
    ) -> Result<RevertResult, String> {
        if self.head().as_deref() != expected_head {
            return Err("Git 的 HEAD 已变化".into());
        }
        let current = super::changes(&self.root)?;
        let mut result = RevertResult {
            applied: Vec::new(),
            skipped: Vec::new(),
        };
        for file in files {
            let working = current
                .files
                .iter()
                .find(|present| present.path == file.path);
            let staged = git(&self.root)
                .args([
                    "--literal-pathspecs",
                    "diff",
                    "--cached",
                    "--quiet",
                    "--",
                    &file.path,
                ])
                .status()
                .map_err(|error| error.to_string())?;
            if !staged.success() {
                result.skipped.push(format!("{} 已暂存", file.path));
                continue;
            }
            let hashes = |header: &str| -> Option<(String, String)> {
                let line = header
                    .lines()
                    .find_map(|line| line.strip_prefix("index "))?;
                let (old, new) = line.split_whitespace().next()?.split_once("..")?;
                Some((old.into(), new.into()))
            };
            let Some((before, after)) = hashes(&file.header) else {
                result.skipped.push(format!("{} 缺少版本信息", file.path));
                continue;
            };
            let expected = if reverse { &after } else { &before };
            let physical = fs::symlink_metadata(self.root.join(&file.path));
            let matches = if expected.bytes().all(|byte| byte == b'0') {
                physical.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            } else {
                physical.is_ok_and(|metadata| metadata.is_file())
                    && output(git(&self.root).args(["hash-object", "--", &file.path]))
                        .is_ok_and(|hash| hash.trim() == expected)
            };
            let committed = working.is_none() && reverse;
            if file.binary || file.hunks.is_empty() || !matches || committed {
                result
                    .skipped
                    .push(format!("{} 已变化、已提交或缺少可用补丁", file.path));
                continue;
            }
            result.applied.push(file.clone());
        }
        if result.applied.is_empty() {
            return Err(result.skipped.join("、"));
        }
        let patch = super::review_patch(result.applied.iter());
        let mut args = vec!["--check"];
        if reverse {
            args.push("--reverse");
        }
        super::apply(&self.root, &args, &patch)?;
        args.remove(0);
        super::apply(&self.root, &args, &patch)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_changes_does_not_refresh_the_user_index() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        run(root, &["init", "-q"]).unwrap();
        fs::write(root.join("sample"), "unchanged\n").unwrap();
        run(root, &["add", "--", "sample"]).unwrap();
        let index = fs::read(root.join(".git/index")).unwrap();
        fs::File::open(root.join("sample"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
            .unwrap();

        super::super::changes(root).unwrap();

        assert!(fs::read(root.join(".git/index")).unwrap() == index);
    }

    #[test]
    fn snapshots_keep_index_untouched_and_capture_only_turn_changes() {
        let repo = tempfile::tempdir().unwrap();
        let private = tempfile::tempdir().unwrap();
        let root = repo.path();
        run(root, &["init", "-q"]).unwrap();
        fs::write(root.join("base.txt"), "committed\n").unwrap();
        run(root, &["add", "--", "base.txt"]).unwrap();
        run(
            root,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "base",
            ],
        )
        .unwrap();
        fs::write(root.join("base.txt"), "already staged\n").unwrap();
        run(root, &["add", "--", "base.txt"]).unwrap();
        fs::write(root.join("note.txt"), "already untracked\n").unwrap();
        let before_index = fs::read(root.join(".git/index")).unwrap();
        let before_objects = run(root, &["count-objects", "-v"]).unwrap();
        let git = Snapshots::open(root, private.path()).unwrap();
        let before = git.capture().unwrap();
        fs::write(root.join("base.txt"), "already staged\nthis turn\n").unwrap();
        fs::write(root.join("new file\tname.txt"), "new\n").unwrap();
        let after = git.capture().unwrap();
        let changes = git.diff(&before, &after).unwrap();
        assert_eq!(changes.additions(), 2);
        assert_eq!(changes.deletions(), 0);
        assert_eq!(changes.files[1].path, "new file\tname.txt");
        let paths = git.path_changes(&before, &after).unwrap();
        let net_start = git
            .tree(
                paths
                    .iter()
                    .map(|(path, before, _)| (path.as_str(), before)),
            )
            .unwrap();
        let net_end = git
            .tree(paths.iter().map(|(path, _, after)| (path.as_str(), after)))
            .unwrap();
        assert_eq!(git.diff(&net_start, &net_end).unwrap().additions(), 2);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), before_index);
        assert_eq!(run(root, &["count-objects", "-v"]).unwrap(), before_objects);
        let head = git.head();
        let outcome = git.revert(&changes.files, true, head.as_deref()).unwrap();
        assert_eq!(outcome.skipped.len(), 1);
        assert!(!root.join("new file\tname.txt").exists());
        let new = &changes.files[1..];
        git.revert(new, false, head.as_deref()).unwrap();
        fs::write(root.join("new file\tname.txt"), "later work\n").unwrap();
        assert!(git.revert(new, true, head.as_deref()).is_err());
        assert_eq!(
            fs::read_to_string(root.join("new file\tname.txt")).unwrap(),
            "later work\n"
        );
    }
}
