//! Working-tree review through the system `git`.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Untracked files larger than this are listed without content.
const MAX_UNTRACKED_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DiffLine {
    pub kind: LineKind,
    pub text: String,
    pub old_number: Option<u32>,
    pub new_number: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Hunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
    pub staged: bool,
    /// The hunk exactly as git printed it, used to build single-hunk patches.
    raw: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub status: FileStatus,
    pub hunks: Vec<Hunk>,
    pub additions: usize,
    pub deletions: usize,
    pub binary: bool,
    pub has_unstaged: bool,
    /// `diff --git` through `+++` lines.
    header: String,
    staged_header: Option<String>,
}

pub(crate) mod snapshots;
pub(crate) mod worktree;

impl FileDiff {
    pub fn staged_without_hunks(&self) -> bool {
        self.staged_header.is_some() && !self.hunks.iter().any(|hunk| hunk.staged)
    }

    pub fn unstaged_without_hunks(&self) -> bool {
        self.has_unstaged && !self.hunks.iter().any(|hunk| !hunk.staged)
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Changes {
    pub files: Vec<FileDiff>,
    pub staged_files: usize,
}

impl Changes {
    pub fn additions(&self) -> usize {
        self.files.iter().map(|file| file.additions).sum()
    }

    pub fn deletions(&self) -> usize {
        self.files.iter().map(|file| file.deletions).sum()
    }

    pub fn staged_blocks(&self) -> usize {
        self.files.iter().map(|file| file.hunks.iter().filter(|hunk| hunk.staged).count()
            + usize::from(file.staged_without_hunks())).sum()
    }

    pub fn unstaged_blocks(&self) -> usize {
        self.files.iter().map(|file| file.hunks.iter().filter(|hunk| !hunk.staged).count()
            + usize::from(file.unstaged_without_hunks())).sum()
    }
}

fn git(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        // A GUI started from a Git hook must still use the selected checkout.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_NAMESPACE")
        .args(["-c", "core.quotepath=false", "-c", "color.ui=false", "-c", "diff.autoRefreshIndex=false"])
        .stdin(Stdio::null());
    command
}

fn run(cwd: &Path, args: &[&str]) -> Result<String, String> {
    output(&mut git(cwd).args(args))
}

fn output(command: &mut Command) -> Result<String, String> {
    let output = command.output().map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

fn apply(cwd: &Path, args: &[&str], patch: &str) -> Result<(), String> {
    let mut child = git(cwd)
        .arg("apply")
        .args(args)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    child
        .stdin
        .take()
        .ok_or("git apply has no stdin")?
        .write_all(patch.as_bytes())
        .map_err(|error| error.to_string())?;
    let output = child.wait_with_output().map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

pub fn is_repository(cwd: &Path) -> bool {
    worktree::validate(cwd).is_ok() && run(cwd, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|out| out.trim() == "true")
}

pub fn branch(cwd: &Path) -> Option<String> {
    worktree::validate(cwd).ok()?;
    run(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .map(|out| out.trim().to_string())
        .filter(|name| !name.is_empty())
}

pub fn changes(cwd: &Path) -> Result<Changes, String> {
    let cwd = worktree::review_root(cwd)?;
    let diff = run(cwd, &["diff", "--no-ext-diff", "--no-color", "-U3"])?;
    let mut files = parse_diff(&diff);

    let untracked = run(cwd, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    for path in untracked.split('\0').filter(|path| !path.is_empty()) {
        files.push(untracked_file(cwd, path));
    }

    let staged = run(cwd, &["diff", "--cached", "--no-ext-diff", "--no-color", "-U3"])?;
    let staged = parse_diff(&staged);
    let staged_files = staged.len();
    for mut cached in staged {
        for hunk in &mut cached.hunks { hunk.staged = true; }
        if let Some(working) = files.iter_mut().find(|file| file.path == cached.path) {
            working.staged_header = Some(cached.header);
            working.additions += cached.additions;
            working.deletions += cached.deletions;
            working.binary |= cached.binary;
            cached.hunks.append(&mut working.hunks);
            working.hunks = cached.hunks;
        } else {
            cached.has_unstaged = false;
            cached.staged_header = Some(std::mem::take(&mut cached.header));
            files.push(cached);
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(Changes { files, staged_files })
}

fn untracked_file(cwd: &Path, path: &str) -> FileDiff {
    let full_path = cwd.join(path);
    let small = std::fs::metadata(&full_path).is_ok_and(|meta| meta.len() <= MAX_UNTRACKED_BYTES);
    let content = small.then(|| std::fs::read(&full_path).ok()).flatten();
    let text = content.and_then(|bytes| String::from_utf8(bytes).ok());
    let lines: Vec<DiffLine> = text
        .as_deref()
        .unwrap_or_default()
        .lines()
        .enumerate()
        .map(|(index, line)| DiffLine {
            kind: LineKind::Added,
            text: line.to_string(),
            old_number: None,
            new_number: Some(index as u32 + 1),
        })
        .collect();
    let additions = lines.len();
    let hunks = if lines.is_empty() {
        Vec::new()
    } else {
        vec![Hunk { header: format!("@@ -0,0 +1,{additions} @@"), lines, staged: false, raw: String::new() }]
    };
    FileDiff {
        path: path.to_string(),
        status: FileStatus::Untracked,
        hunks,
        additions,
        deletions: 0,
        binary: text.is_none() && small,
        has_unstaged: true,
        header: String::new(),
        staged_header: None,
    }
}

pub fn parse_diff(diff: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut old_line = 0;
    let mut new_line = 0;
    for line in diff.split_inclusive('\n') {
        let content = line.trim_end_matches('\n');
        if let Some(rest) = content.strip_prefix("diff --git ") {
            let path = rest.rsplit_once(" b/").map(|(_, b)| b).unwrap_or(rest).to_string();
            files.push(FileDiff {
                path,
                status: FileStatus::Modified,
                hunks: Vec::new(),
                additions: 0,
                deletions: 0,
                binary: false,
                has_unstaged: true,
                header: String::new(),
                staged_header: None,
            });
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if content.starts_with("@@") {
            (old_line, new_line) = parse_hunk_start(content);
            file.hunks.push(Hunk { header: content.to_string(), lines: Vec::new(), staged: false, raw: line.to_string() });
            continue;
        }
        let Some(hunk) = file.hunks.last_mut() else {
            // Still in the file header.
            file.header.push_str(line);
            if content.starts_with("new file mode") {
                file.status = FileStatus::Added;
            } else if content.starts_with("deleted file mode") {
                file.status = FileStatus::Deleted;
            } else if content.starts_with("rename to") {
                file.status = FileStatus::Renamed;
            } else if content.starts_with("Binary files") {
                file.binary = true;
            }
            continue;
        };
        hunk.raw.push_str(line);
        let (kind, text) = match content.chars().next() {
            Some('+') => (LineKind::Added, &content[1..]),
            Some('-') => (LineKind::Removed, &content[1..]),
            Some(' ') => (LineKind::Context, &content[1..]),
            // "\ No newline at end of file" and anything unexpected.
            _ => continue,
        };
        let (old_number, new_number) = match kind {
            LineKind::Added => {
                new_line += 1;
                file.additions += 1;
                (None, Some(new_line - 1))
            }
            LineKind::Removed => {
                old_line += 1;
                file.deletions += 1;
                (Some(old_line - 1), None)
            }
            LineKind::Context => {
                old_line += 1;
                new_line += 1;
                (Some(old_line - 1), Some(new_line - 1))
            }
        };
        hunk.lines.push(DiffLine { kind, text: text.to_string(), old_number, new_number });
    }
    files
}

/// `@@ -12,7 +12,8 @@ ...` -> (12, 12)
fn parse_hunk_start(header: &str) -> (u32, u32) {
    let mut parts = header.split_whitespace().skip(1);
    let parse = |part: Option<&str>| -> u32 {
        part.and_then(|part| part[1..].split(',').next())
            .and_then(|number| number.parse().ok())
            .unwrap_or(0)
    };
    let old = parse(parts.next());
    let new = parse(parts.next());
    (old, new)
}

fn hunk_patch(file: &FileDiff, hunk: &Hunk) -> String {
    format!("{}{}", file.header, hunk.raw)
}

pub(crate) fn review_patch<'a>(files: impl Iterator<Item = &'a FileDiff>) -> String {
    let mut patch = String::new();
    for file in files.filter(|file| !file.binary && !file.header.is_empty()) {
        patch.push_str(&file.header);
        for hunk in &file.hunks { patch.push_str(&hunk.raw); }
    }
    patch
}

pub fn toggle_stage_hunk(cwd: &Path, file: &FileDiff, hunk: &Hunk) -> Result<(), String> {
    if hunk.staged {
        let header = file.staged_header.as_deref().ok_or("没有此改动块的暂存记录")?;
        return apply(cwd, &["--cached", "-R"], &format!("{header}{}", hunk.raw));
    }
    if file.status == FileStatus::Untracked {
        return stage_file(cwd, file);
    }
    apply(cwd, &["--cached"], &hunk_patch(file, hunk))
}

pub fn revert_hunk(cwd: &Path, file: &FileDiff, hunk: &Hunk) -> Result<(), String> {
    if hunk.staged { return Err("撤销已暂存的改动前，请先取消暂存".into()); }
    if file.status == FileStatus::Untracked {
        return revert_file(cwd, file);
    }
    apply(cwd, &["-R"], &hunk_patch(file, hunk))
}

pub fn stage_file(cwd: &Path, file: &FileDiff) -> Result<(), String> {
    run(cwd, &["add", "--", &file.path]).map(drop)
}

/// Discard the working-tree change. Untracked files are deleted.
pub fn revert_file(cwd: &Path, file: &FileDiff) -> Result<(), String> {
    if !file.has_unstaged { return Ok(()); }
    if file.status == FileStatus::Untracked {
        return std::fs::remove_file(cwd.join(&file.path)).map_err(|error| error.to_string());
    }
    run(cwd, &["checkout", "--", &file.path]).map(drop)
}

pub fn stage_all(cwd: &Path) -> Result<(), String> {
    run(cwd, &["add", "-A"]).map(drop)
}

pub fn unstage_file(cwd: &Path, file: &FileDiff) -> Result<(), String> {
    let mut args = vec!["diff", "--cached", "--binary", "--no-ext-diff", "--no-color", "--", &file.path];
    if let Some(old) = file.staged_header.as_ref().and_then(|header| header.lines().find_map(|line| line.strip_prefix("rename from "))) {
        args.push(old);
    }
    let patch = run(cwd, &args)?;
    if patch.is_empty() { return Ok(()); }
    apply(cwd, &["--cached", "-R"], &patch)
}

pub fn unstage_all(cwd: &Path) -> Result<(), String> {
    let patch = run(cwd, &["diff", "--cached", "--binary", "--no-ext-diff", "--no-color"])?;
    if patch.is_empty() { return Ok(()); }
    apply(cwd, &["--cached", "-R"], &patch)
}

pub fn revert_all(cwd: &Path, changes: &Changes) -> Result<(), String> {
    for file in &changes.files {
        revert_file(cwd, file)?;
    }
    Ok(())
}

pub struct CommitScope {
    pub branch: String,
    pub staged: bool,
    pub files: usize,
    pub blocks: usize,
    pub additions: usize,
    pub deletions: usize,
    pub diff: String,
    tree: String,
    head: Option<String>,
}

pub fn commit_scope(cwd: &Path) -> Result<CommitScope, String> {
    let cwd = worktree::review_root(cwd)?;
    let reference = run(cwd, &["symbolic-ref", "--quiet", "HEAD"])
        .map_err(|_| "当前不在分支上，无法确认提交目标".to_owned())?;
    let branch = reference.trim().strip_prefix("refs/heads/").ok_or("当前不在本地分支上")?.to_owned();
    let head = run(cwd, &["rev-parse", "--verify", "HEAD"]).ok().map(|head| head.trim().to_owned());
    let staged = !run(cwd, &["diff", "--cached", "--name-only", "-z"])?.is_empty();
    let temporary = tempfile::tempdir().map_err(|error| error.to_string())?;
    let index = temporary.path().join("index");
    let command = || {
        let mut command = git(cwd);
        command.env("GIT_INDEX_FILE", &index);
        command
    };
    let tree = if staged {
        let tree = run(cwd, &["write-tree"])?.trim().to_owned();
        output(command().args(["read-tree", &tree]))?;
        tree
    } else {
        if head.is_some() {
            output(command().args(["read-tree", "HEAD"]))?;
        }
        output(command().args(["add", "-A"]))?;
        output(command().arg("write-tree"))?.trim().to_owned()
    };
    let files = output(command().args(["diff", "--cached", "--name-only", "-z"]))?
        .split_terminator('\0').count();
    if files == 0 {
        return Err("没有可提交的改动".into());
    }
    let diff = output(command().args(["diff", "--cached", "--no-ext-diff", "--no-textconv", "--no-color", "-U3"]))?;
    let parsed = parse_diff(&diff);
    Ok(CommitScope {
        branch, staged, files, tree, head,
        blocks: parsed.iter().map(|file| file.hunks.len().max(1)).sum(),
        additions: parsed.iter().map(|file| file.additions).sum(),
        deletions: parsed.iter().map(|file| file.deletions).sum(),
        diff,
    })
}

pub fn commit_examples(cwd: &Path) -> String {
    run(cwd, &["log", "-20", "--format=%s"]).unwrap_or_default()
}

pub fn commit_checked(cwd: &Path, scope: &CommitScope, message: &str) -> Result<String, String> {
    let cwd = worktree::review_root(cwd)?;
    let now = commit_scope(cwd)?;
    if (now.branch, now.head, now.tree, now.staged) != (scope.branch.clone(), scope.head.clone(), scope.tree.clone(), scope.staged) {
        return Err("分支或提交范围已变化，请重新打开提交弹窗核对".into());
    }
    if !scope.staged {
        stage_all(cwd)?;
    }
    if run(cwd, &["write-tree"])?.trim() != scope.tree {
        return Err("暂存区已变化，未提交".into());
    }
    run(cwd, &["commit", "-m", message])?;
    run(cwd, &["rev-parse", "HEAD"]).map(|hash| hash.trim().to_string())
}

pub fn push_commit(cwd: &Path, branch: &str, hash: &str) -> Result<(), String> {
    let cwd = worktree::review_root(cwd)?;
    output(git(cwd).env("GIT_TERMINAL_PROMPT", "0")
        .args(["push", "origin", &format!("{hash}:refs/heads/{branch}")])).map(drop)
}

#[cfg(test)]
fn commit(cwd: &Path, message: &str) -> Result<String, String> {
    commit_checked(cwd, &commit_scope(cwd)?, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approved_commit_scope_excludes_unstaged_files_and_rejects_new_staging() {
        let repo = tempfile::tempdir().unwrap();
        let cwd = repo.path();
        run(cwd, &["init", "-q", "-b", "fixture"]).unwrap();
        run(cwd, &["config", "user.name", "Peregrine Test"]).unwrap();
        run(cwd, &["config", "user.email", "test@example.invalid"]).unwrap();
        let staged = cwd.join("staged.txt");
        let other = cwd.join("other.txt");
        std::fs::write(&staged, "base\n").unwrap();
        commit(cwd, "initial").unwrap();
        std::fs::write(&staged, "approved\n").unwrap();
        std::fs::write(&other, "private extra change\n").unwrap();
        run(cwd, &["add", "staged.txt"]).unwrap();
        let scope = commit_scope(cwd).unwrap();
        assert!(scope.staged);
        assert_eq!((scope.files, scope.blocks, scope.additions, scope.deletions), (1, 1, 1, 1));
        assert!(scope.diff.contains("+approved"));
        assert!(!scope.diff.contains("private extra change"));
        run(cwd, &["add", "other.txt"]).unwrap();
        assert!(commit_checked(cwd, &scope, "approved scope").is_err());
        run(cwd, &["reset", "HEAD", "--", "other.txt"]).unwrap();
        let hash = commit_checked(cwd, &scope, "approved scope").unwrap();
        assert_eq!(run(cwd, &["show", "HEAD:staged.txt"]).unwrap(), "approved\n");
        assert!(run(cwd, &["show", "HEAD:other.txt"]).is_err());
        assert!(push_commit(cwd, &scope.branch, &hash).is_err());
        assert_eq!(run(cwd, &["rev-parse", "HEAD"]).unwrap().trim(), hash);
        let remote = tempfile::tempdir().unwrap();
        run(remote.path(), &["init", "--bare", "-q"]).unwrap();
        run(cwd, &["remote", "add", "origin", remote.path().to_str().unwrap()]).unwrap();
        push_commit(cwd, &scope.branch, &hash).unwrap();
        assert_eq!(run(remote.path(), &["rev-parse", "refs/heads/fixture"]).unwrap().trim(), hash);
    }

    #[test]
    fn previewing_all_changes_does_not_stage_anything() {
        let repo = tempfile::tempdir().unwrap();
        let cwd = repo.path();
        run(cwd, &["init", "-q", "-b", "fixture"]).unwrap();
        std::fs::write(cwd.join("new.txt"), "new file\n").unwrap();
        let scope = commit_scope(cwd).unwrap();
        assert!(!scope.staged);
        assert!(scope.diff.contains("+new file"));
        assert!(run(cwd, &["diff", "--cached", "--name-only"]).unwrap().is_empty());
        assert!(run(cwd, &["ls-files"]).unwrap().is_empty());
    }

    #[test]
    fn parses_hunks_and_numbers() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3,3 +3,4 @@ fn x\n one\n-two\n+deux\n+zwei\n three\n";
        let files = parse_diff(diff);
        assert_eq!(files.len(), 1);
        let file = &files[0];
        assert_eq!(file.path, "src/a.rs");
        assert_eq!((file.additions, file.deletions), (2, 1));
        let lines = &file.hunks[0].lines;
        assert_eq!(lines[0].old_number, Some(3));
        assert_eq!(lines[1].old_number, Some(4));
        assert_eq!(lines[2].new_number, Some(4));
        assert_eq!(lines[4].new_number, Some(6));
        assert!(hunk_patch(file, &file.hunks[0]).starts_with("diff --git a/src/a.rs b/src/a.rs\nindex"));
    }

    #[test]
    fn staging_and_unstaging_patch_blocks_never_changes_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let file = cwd.join("sample.txt");
        run(cwd, &["init", "-q"]).unwrap();
        run(cwd, &["config", "user.name", "Peregrine Test"]).unwrap();
        run(cwd, &["config", "user.email", "test@example.invalid"]).unwrap();
        let base = (1..=32).map(|line| format!("line {line:02}\n")).collect::<String>();
        std::fs::write(&file, &base).unwrap();
        commit(cwd, "initial").unwrap();
        let changed = base.replace("line 04", "first edit").replace("line 28", "last edit");
        std::fs::write(&file, &changed).unwrap();
        let initial = changes(cwd).unwrap();
        assert_eq!((initial.staged_blocks(), initial.unstaged_blocks()), (0, 2));
        toggle_stage_hunk(cwd, &initial.files[0], &initial.files[0].hunks[0]).unwrap();
        let partial = changes(cwd).unwrap();
        assert_eq!((partial.staged_blocks(), partial.unstaged_blocks()), (1, 1));
        assert!(partial.files[0].hunks[0].staged);
        toggle_stage_hunk(cwd, &partial.files[0], &partial.files[0].hunks[1]).unwrap();
        let all = changes(cwd).unwrap();
        assert_eq!((all.staged_blocks(), all.unstaged_blocks()), (2, 0));
        toggle_stage_hunk(cwd, &all.files[0], &all.files[0].hunks[0]).unwrap();
        let patch = run(cwd, &["diff", "--cached"]).unwrap();
        assert!(patch.contains("last edit") && !patch.contains("first edit"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), changed);
        unstage_all(cwd).unwrap();
        assert_eq!(changes(cwd).unwrap().staged_blocks(), 0);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), changed);
    }
}
