//! Each worker reads its own snapshot of the live checkout. Its structured
//! edits are applied to a disposable candidate, never the review baseline.
//! Only the validated edit list can go back to the parent, not test artifacts.
use super::*;
use std::{
    fs, io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tempfile::TempDir;

/// Only the isolated runner can construct the executable identity. The member
/// number is for display and is not part of the permission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberTest {
    pub member: usize,
    pub label: String,
    #[cfg(target_os = "macos")]
    pub command: agent_orchestration::isolated_edit::TestCommand,
}

pub type Permit = Box<dyn FnOnce(Vec<MemberTest>) -> bool + Send>;
pub type Root = Arc<TempDir>;
pub type Checks = Vec<(usize, String)>;

fn snapshot(source: &Path, dest: &Path, cancel: &AtomicBool) -> io::Result<BTreeSet<String>> {
    fs::create_dir(dest)?;
    let mut files = BTreeSet::new();
    let mut size = 0;
    let walker = ignore::WalkBuilder::new(source)
        .hidden(false)
        .follow_links(false)
        .git_global(false)
        .require_git(false)
        .parents(false)
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git"
                    | ".hg"
                    | ".svn"
                    | "node_modules"
                    | "target"
                    | ".venv"
                    | "venv"
                    | "__pycache__"
                    | ".ssh"
                    | ".aws"
                    | ".pi"
                    | ".codex"
                    | ".claude"
            ) && name != ".env"
                && !name.starts_with(".env.")
                && !name.ends_with(".pem")
                && !name.ends_with(".key")
        })
        .build();
    for entry in walker {
        if cancel.load(Ordering::Acquire) {
            return Err(io::Error::other("已停止"));
        }
        let e = entry.map_err(io::Error::other)?;
        if !e.file_type().is_some_and(|f| f.is_file()) {
            continue;
        }
        let rel = e.path().strip_prefix(source).map_err(io::Error::other)?;
        let path = dest.join(rel);
        let metadata = e.path().symlink_metadata()?;
        if !metadata.is_file() {
            continue;
        }
        size += metadata.len();
        if files.len() >= 50000 || size > 1024 * 1024 * 1024 {
            return Err(io::Error::other("项目超过独立工作区限制"));
        }
        fs::create_dir_all(path.parent().unwrap())?;
        fs::copy(e.path(), &path)?;
        files.insert(rel.to_string_lossy().into_owned());
    }
    Ok(files)
}

pub fn prepare(project: &Path, roots: &[Root], cancel: &AtomicBool) -> Result<(), String> {
    crate::git::worktree::validate(project)?;
    for root in roots {
        let dest = root.path().join("source");
        if dest.exists() {
            fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
        }
        let src = roots[0].path().join("source");
        snapshot(if dest == src { project } else { &src }, &dest, cancel)
            .map_err(|e| format!("准备独立开发目录失败：{e}"))?;
    }
    Ok(())
}

fn apply(work: &Path, proposal: &Proposal) -> Result<Vec<String>, String> {
    let paths = proposal.paths().collect::<BTreeSet<_>>();
    if paths.is_empty() {
        return Err("成员没有提供实现".into());
    }
    for name in &paths {
        let edits = proposal
            .edits
            .iter()
            .filter(|e| e.path == *name)
            .collect::<Vec<_>>();
        validate_file(work, name, &edits)?;
        let path = work.join(name);
        let content = if edits[0].before.is_empty() {
            edits[0].after.clone()
        } else {
            let mut text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
            let mut changes = edits
                .into_iter()
                .map(|e| (text.find(&e.before).unwrap(), e))
                .collect::<Vec<_>>();
            changes.sort_by_key(|(start, _)| std::cmp::Reverse(*start));
            for (start, e) in changes {
                text.replace_range(start..start + e.before.len(), &e.after);
            }
            text
        };
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(&path, content).map_err(|e| format!("写入独立目录 {name} 失败：{e}"))?;
    }
    Ok(paths.into_iter().map(str::to_owned).collect())
}

pub fn check(
    project: PathBuf,
    parts: Vec<(usize, Root, Proposal)>,
    permit: Option<Permit>,
    cancel: &AtomicBool,
) -> Result<Checks, String> {
    let mut checks = Vec::new();
    #[cfg(target_os = "macos")]
    let mut jobs = Vec::new();
    let path = std::env::var_os("PATH").unwrap_or_default();
    for (i, root, proposal) in parts {
        let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
        let work = scratch
            .path()
            .canonicalize()
            .map_err(|e| e.to_string())?
            .join("candidate");
        let mut files =
            snapshot(&root.path().join("source"), &work, cancel).map_err(|e| e.to_string())?;
        let changed = match apply(&work, &proposal) {
            Ok(paths) => paths,
            Err(e) => {
                checks.push((i, format!("独立副本无法应用，请修正原文和替换范围：{e}")));
                continue;
            }
        };
        files.extend(changed.iter().cloned());
        let info = format!("独立目录已写入 {}", changed.join("、"));
        if permit.is_none() {
            checks.push((i, format!("{info}，未运行独立测试")));
            continue;
        }
        #[cfg(target_os = "macos")]
        match agent_orchestration::isolated_edit::member_test(
            &project, &work, &files, &changed, &path,
        ) {
            Ok(command) => jobs.push((i, info, scratch, work, command)),
            Err(e) => checks.push((i, format!("{info}，未找到可用测试：{e}"))),
        }
        #[cfg(not(target_os = "macos"))]
        checks.push((i, format!("{info}，此平台未启用隔离测试")));
    }
    #[cfg(target_os = "macos")]
    if !jobs.is_empty() && !cancel.load(Ordering::Acquire) {
        let allowed = permit.unwrap()(
            jobs.iter()
                .map(|(i, _, _, _, cmd)| MemberTest {
                    member: i + 1,
                    label: cmd.display().to_owned(),
                    command: cmd.clone(),
                })
                .collect(),
        );
        std::thread::scope(|scope| {
            let mut handles = vec![];
            for (i, info, scratch, work, command) in jobs {
                let project = &project;
                let path = &path;
                handles.push(scope.spawn(move || {
                    if !allowed {
                        return (i, format!("{info}，未获准运行独立测试"));
                    }
                    let outcome = match agent_orchestration::isolated_edit::run_member_test(
                        &command,
                        project,
                        &work,
                        scratch.path(),
                        path,
                        cancel,
                    ) {
                        Ok((status, log)) => {
                            let status = match status {
                                Some(true) => "通过",
                                Some(false) => "失败",
                                None => "已停止或超时",
                            };
                            let tail = log
                                .chars()
                                .rev()
                                .take(2200)
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                                .collect::<String>();
                            format!("{status}\n{tail}")
                        }
                        Err(e) => format!("未完成：{e}"),
                    };
                    (i, format!("{info}，{} {outcome}", command.display()))
                }));
            }
            for h in handles {
                checks.push(h.join().map_err(|_| "独立测试异常退出")?);
            }
            Ok::<_, String>(())
        })?;
    }
    checks.sort_by_key(|c| c.0);
    Ok(checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolates_dirty_files_new_files_and_denied_commands() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        fs::write(root.join("example.py"), "one two").unwrap();
        fs::write(root.join("test_it.py"), "raise RuntimeError()").unwrap();
        fs::write(root.join(".env"), "fixture").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("example.py"), root.join("link")).unwrap();
        let dirs = (0..2)
            .map(|_| Arc::new(tempfile::tempdir().unwrap()))
            .collect::<Vec<_>>();
        let cancel = AtomicBool::new(false);
        prepare(root, &dirs, &cancel).unwrap();
        let a = dirs[0].path().join("source");
        let b = dirs[1].path().join("source");
        assert!(!a.join(".env").exists() && !a.join("link").exists());
        let p=Proposal::parse(r#"{"message":"a","edits":[{"path":"example.py","before":"one","after":"two"},{"path":"example.py","before":"two","after":"1"},{"path":"sub/new","before":"","after":"new"}]}"#).unwrap();
        let checks = check(
            root.into(),
            vec![(0, dirs[0].clone(), p.clone())],
            Some(Box::new(|_| false)),
            &cancel,
        )
        .unwrap();
        assert!(checks[0].1.contains("未"));
        apply(&a, &p).unwrap();
        assert_eq!(fs::read_to_string(a.join("example.py")).unwrap(), "two 1");
        assert_eq!(fs::read_to_string(a.join("sub/new")).unwrap(), "new");
        for origin in [root, &b] {
            assert_eq!(
                fs::read_to_string(origin.join("example.py")).unwrap(),
                "one two"
            );
            assert!(!origin.join("sub").exists());
        }
        cancel.store(true, Ordering::Release);
        assert!(prepare(root, &dirs, &cancel).is_err());
    }
}
