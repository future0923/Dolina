//! A worktree is just another working directory for a normal conversation.
use super::{git, output};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    crate::host::data_dir().join("worktrees")
}

pub(crate) fn managed(cwd: &Path) -> bool {
    cwd.starts_with(root())
}

// Check Git's two-way link, not just the existence of a directory. A missing
// checkout must never let discovery walk up to an unrelated repository.
pub(crate) fn validate(cwd: &Path) -> Result<(), String> {
    review_root(cwd).map(drop)
}

// Git diff reports paths relative to the repository, even when the project
// opened for the agent is just one of its subdirectories.
pub(crate) fn review_root(cwd: &Path) -> Result<&Path, String> {
    let base = root();
    if !cwd.starts_with(&base) {
        return Ok(cwd);
    }
    linked_root(cwd, &base)
        .ok_or_else(|| "会话的 Worktree 已移动、删除或失去关联，请先恢复工作目录。".into())
}

fn linked_root<'a>(cwd: &'a Path, base: &Path) -> Option<&'a Path> {
    let mut parts = cwd.strip_prefix(base).ok()?.iter();
    let id = parts.next()?.to_str()?;
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    parts.next()?;
    let top = cwd.ancestors().nth(parts.count())?;
    let canonical = base.canonicalize().ok()?.join(cwd.strip_prefix(base).ok()?);
    if !cwd.is_dir() || cwd.canonicalize().ok()? != canonical {
        return None;
    }
    let mut path = cwd;
    while path != top {
        if path.join(".git").symlink_metadata().is_ok() {
            return None;
        }
        path = path.parent()?;
    }
    let marker = top.join(".git");
    if !marker.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let file = std::fs::read_to_string(&marker).ok()?;
    let admin = top.join(file.trim_end().strip_prefix("gitdir: ")?);
    let back = std::fs::read_to_string(admin.join("gitdir")).ok()?;
    let common = std::fs::read_to_string(admin.join("commondir")).ok()?;
    if !admin.join("HEAD").is_file()
        || !admin.join(common.trim_end()).join("objects").is_dir()
        || admin.join(back.trim_end()).canonicalize().ok()? != marker.canonicalize().ok()?
    {
        return None;
    }
    Some(top)
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    output(
        git(cwd)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args),
    )
}

#[derive(PartialEq, Eq)]
pub(crate) struct Checkout {
    pub source: PathBuf,
    pub cwd: PathBuf,
    pub branch: String,
    revision: String,
    base: PathBuf,
}

impl Checkout {
    // Only for a newly prepared checkout abandoned before its first prompt.
    // Never force removal, touch another branch or discard ignored files.
    pub fn discard_unused(self) {
        if let Err(error) = self.try_discard() {
            log::warn!("Kept unused Worktree {}: {error}", self.cwd.display());
        }
    }

    fn try_discard(&self) -> Result<(), String> {
        let top = linked_root(&self.cwd, &self.base).ok_or("invalid checkout")?;
        let reference = format!("refs/heads/{}", self.branch);
        if run_git(top, &["symbolic-ref", "HEAD"])?.trim_end() != reference
            || run_git(top, &["rev-parse", "HEAD"])?.trim_end() != self.revision
            || !run_git(
                top,
                &[
                    "status",
                    "--porcelain",
                    "--ignored",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
            )?
            .is_empty()
        {
            return Err("checkout changed".into());
        }
        run_git(
            &self.source,
            &[
                "worktree",
                "remove",
                "--",
                top.to_str().ok_or("invalid path")?,
            ],
        )?;
        let _ = std::fs::remove_dir(top.parent().unwrap());
        // Git refuses -d if a branch is in use or no longer merged.
        if run_git(&self.source, &["rev-parse", "--verify", &reference])?.trim_end()
            == self.revision
        {
            run_git(&self.source, &["branch", "-d", "--", &self.branch])?;
        }
        Ok(())
    }
}

pub(crate) fn create(cwd: &Path, expected_branch: &str) -> Result<Checkout, String> {
    checkout(cwd, expected_branch, &root())
}

fn checkout(cwd: &Path, expected_branch: &str, base: &Path) -> Result<Checkout, String> {
    let run = |args: &[&str]| run_git(cwd, args);
    let revision = run(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let branch = run(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    if branch.trim_end() != expected_branch {
        return Err("当前分支已变化，请确认分支后重新发送。".into());
    }
    let top = PathBuf::from(run(&["rev-parse", "--show-toplevel"])?.trim_end());
    let source = cwd.canonicalize().map_err(|error| error.to_string())?;
    let relative = source
        .strip_prefix(&top)
        .map_err(|_| "无法确定项目在仓库中的位置")?;
    if !relative.as_os_str().is_empty() {
        let object = format!(
            "{}:{}",
            revision.trim_end(),
            relative.to_str().ok_or("项目路径无效")?
        );
        if run(&["cat-file", "-t", &object])?.trim_end() != "tree" {
            return Err("当前提交中找不到项目目录".into());
        }
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("peregrine/task-{}", &id[..10]);
    let target = base
        .join(&id)
        .join(top.file_name().ok_or("无法确定仓库名称")?);
    if target.starts_with(&top) {
        return Err("Worktree 目录不能位于原仓库内。".into());
    }
    let path = target.to_str().ok_or("Worktree 路径无效")?;
    std::fs::create_dir_all(base).map_err(|err| err.to_string())?;
    if base
        .canonicalize()
        .map_err(|e| e.to_string())?
        .starts_with(&top)
    {
        return Err("Worktree 目录不能位于原仓库内。".into());
    }
    let parent = target.parent().unwrap();
    std::fs::create_dir(parent).map_err(|err| err.to_string())?;
    if let Err(err) = run(&[
        "worktree",
        "add",
        "-b",
        &name,
        "--",
        path,
        revision.trim_end(),
    ]) {
        // Only an empty directory belongs to us after a failed add.
        let _ = std::fs::remove_dir(parent);
        return Err(err);
    }
    let checkout = Checkout {
        source: cwd.to_owned(),
        cwd: if relative.as_os_str().is_empty() {
            target.clone()
        } else {
            target.join(relative)
        },
        branch: name,
        revision: revision.trim_end().to_owned(),
        base: base.to_owned(),
    };
    if linked_root(&checkout.cwd, base) != Some(target.as_path())
        || !run(&["rev-parse", "--abbrev-ref", "HEAD"])
            .is_ok_and(|b| b.trim_end() == expected_branch)
        || !run(&["rev-parse", "HEAD"]).is_ok_and(|r| r.trim_end() == checkout.revision)
    {
        checkout.discard_unused();
        return Err("分支或项目目录已变化，请确认后重新发送。".into());
    }
    Ok(checkout)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn project() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("app repo");
        let cwd = repo.join("src");
        let store = root.join("linked trees");
        std::fs::create_dir_all(&cwd).unwrap();
        let run = |args: &[&str]| super::super::run(&repo, args).unwrap();
        run(&["init", "-b", "main"]);
        std::fs::write(cwd.join("file"), "base").unwrap();
        run(&["add", "src/file"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.org"]);
        run(&["commit", "-m", "base"]);
        (tmp, repo, store)
    }

    #[test]
    fn abandoned_checkout_is_removed_only_while_untouched() {
        let (_tmp, repo, store) = project();
        let tree = checkout(&repo, "main", &store).unwrap();
        let run = |args: &[&str]| super::super::run(&repo, args).unwrap();
        let ignored = tree.cwd.join("build");
        std::fs::write(repo.join(".git/info/exclude"), "build\n").unwrap();
        std::fs::write(&ignored, "keep").unwrap();
        assert!(tree.try_discard().is_err());
        assert_eq!(std::fs::read_to_string(&ignored).unwrap(), "keep");
        std::fs::remove_file(ignored).unwrap();
        let path = tree.cwd.to_str().unwrap();
        run(&["worktree", "lock", path]);
        assert!(tree.try_discard().is_err());
        run(&["worktree", "unlock", path]);
        tree.try_discard().unwrap();
        assert!(!tree.cwd.parent().unwrap().exists());
        assert!(!run(&["branch", "--list"]).contains(&tree.branch));
        assert_eq!(run(&["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn missing_replaced_or_moved_worktree_never_resolves_to_the_original() {
        let (_tmp, repo, store) = project();
        let tree = checkout(&repo, "main", &store).unwrap();
        let src = tree.cwd.join("src");
        assert_eq!(linked_root(&src, &store), Some(tree.cwd.as_path()));
        std::fs::rename(&tree.cwd, store.join("moved")).unwrap();
        assert!(linked_root(&src, &store).is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&repo, &tree.cwd).unwrap();
            assert!(linked_root(&src, &store).is_none());
            std::fs::remove_file(&tree.cwd).unwrap();
        }
        std::fs::create_dir_all(&src).unwrap();
        assert!(linked_root(&src, &store).is_none());
        assert!(tree.try_discard().is_err());
        assert_eq!(
            std::fs::read_to_string(repo.join("src/file")).unwrap(),
            "base"
        );
    }

    #[test]
    fn independent_sessions_can_commit_merge_and_retire_using_normal_git() {
        let (_tmp, repo, store) = project();
        let a = checkout(&repo, "main", &store).unwrap();
        let b = checkout(&repo, "main", &store).unwrap();
        assert_ne!(a.branch, b.branch);
        let edit = |root: &Path| root.join("src/file");
        std::fs::write(edit(&a.cwd), "first").unwrap();
        super::super::stage_all(&a.cwd).unwrap();
        assert!(a.try_discard().is_err());
        let scope = super::super::commit_scope(&a.cwd).unwrap();
        assert!(scope.staged);
        assert_eq!(scope.branch, a.branch);
        let hash = super::super::commit_checked(&a.cwd, &scope, "first").unwrap();
        assert!(a.try_discard().is_err());
        assert_eq!(std::fs::read_to_string(edit(&repo)).unwrap(), "base");
        let run = |args: &[&str]| super::super::run(&repo, args).unwrap();
        run(&["merge", "--ff-only", &a.branch]);
        assert_eq!(run(&["rev-parse", "HEAD"]).trim(), hash);
        assert_eq!(std::fs::read_to_string(edit(&repo)).unwrap(), "first");
        run(&["worktree", "remove", a.cwd.to_str().unwrap()]);
        assert_eq!(run(&["rev-parse", &a.branch]).trim(), hash);
        assert_eq!(std::fs::read_to_string(edit(&b.cwd)).unwrap(), "base");
        assert_eq!(super::super::branch(&b.cwd), Some(b.branch));
    }

    #[test]
    fn branch_and_checkout_start_at_head_and_keep_the_original_untouched() {
        let (_tmp, repo, store) = project();
        let cwd = repo.join("src");
        let run = |args: &[&str]| super::super::run(&repo, args).unwrap();
        std::fs::write(cwd.join("file"), "staged").unwrap();
        run(&["add", "src/file"]);
        std::fs::write(cwd.join("file"), "local").unwrap();
        assert!(checkout(&cwd, "wrong", &store).is_err());
        let prepared = checkout(&cwd, "main", &store).unwrap();
        let (linked, name) = (prepared.cwd.clone(), prepared.branch.clone());
        assert_eq!(super::super::branch(&linked), Some(name.clone()));
        assert!(run(&["worktree", "list", "--porcelain"]).contains(&format!("refs/heads/{name}")));
        assert_eq!(
            std::fs::read_to_string(linked.join("file")).unwrap(),
            "base"
        );
        std::fs::write(linked.join("file"), "new").unwrap();
        assert_eq!(std::fs::read_to_string(cwd.join("file")).unwrap(), "local");
        assert_eq!(run(&["show", ":src/file"]), "staged");
        assert_eq!(super::super::branch(&cwd).as_deref(), Some("main"));
    }
}
