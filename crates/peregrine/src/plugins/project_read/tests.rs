//! Offline repositories only. Neither the caller's checkout nor Git config is used.
use super::Access;
use peregrine_plugin_sdk::{
    Scope,
    project::{Git, Project, Projects, ReadError, Revision},
};
use smol::block_on;
use std::{fs, path::Path, process::Command};

fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(path)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn absorbed_submodule_requires_its_parent_grant_and_reciprocal_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let child = parent.join("vendor/mobile app");
    fs::create_dir_all(&child).unwrap();
    git(&parent, &["init", "-q", "-b", "main"]);
    git(&child, &["init", "-q", "-b", "mobile"]);
    git(&child, &["commit", "-q", "--allow-empty", "-m", "mobile"]);
    let commit = git(&child, &["rev-parse", "HEAD"]);
    git(
        &parent,
        &[
            "config",
            "-f",
            ".gitmodules",
            "submodule.app.path",
            "vendor/mobile app",
        ],
    );
    git(&parent, &["add", ".gitmodules", "vendor/mobile app"]);
    git(&parent, &["submodule", "absorbgitdirs"]);
    assert!(child.join(".git").is_file());

    let scope = Scope::default();
    let isolated = Access::new("sample.notes", Some(project(&child)), scope.lifetime());
    let isolated_id = block_on(isolated.roots()).unwrap().remove(0).id;
    assert_eq!(
        block_on(isolated.inspect(&isolated_id)),
        Err(ReadError::OutsideScope)
    );

    let mut p = project(&parent);
    p.extra_dirs.push(child.clone());
    let access = Access::new("sample.notes", Some(p), scope.lifetime());
    let id = block_on(access.roots()).unwrap().remove(1).id;
    let repo = block_on(access.inspect(&id)).unwrap();
    assert_eq!(repo.branch.as_deref(), Some("mobile"));
    assert_eq!(
        block_on(access.resolve(&id, Revision::Head))
            .unwrap()
            .commit,
        commit
    );

    let config = ".git/modules/app/config";
    git(
        &parent,
        &["config", "-f", config, "core.worktree", "../../.."],
    );
    assert_eq!(
        block_on(access.resolve(&id, Revision::Head)),
        Err(ReadError::OutsideScope)
    );

    // A correct backlink does not authorize arbitrary metadata outside .git/modules.
    git(
        &parent,
        &[
            "config",
            "-f",
            config,
            "core.worktree",
            child.to_str().unwrap(),
        ],
    );
    fs::rename(parent.join(".git/modules/app"), parent.join("other")).unwrap();
    fs::write(child.join(".git"), "gitdir: ../../other\n").unwrap();
    assert_eq!(block_on(access.inspect(&id)), Err(ReadError::OutsideScope));
}

fn project(path: &Path) -> Project {
    Project {
        name: "同名项目".into(),
        root: path.canonicalize().unwrap(),
        extra_dirs: Vec::new(),
    }
}

#[test]
fn multiple_roots_keep_their_order_and_do_not_discover_a_parent_repo() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    git(first.path(), &["init", "-q", "-b", "main"]);
    git(
        first.path(),
        &["commit", "-q", "--allow-empty", "-m", "first"],
    );
    git(second.path(), &["init", "-q", "-b", "mobile"]);
    let mut p = project(first.path());
    let nested = p.root.join("nested");
    fs::create_dir(&nested).unwrap();
    p.extra_dirs = vec![second.path().into(), p.root.join("."), nested.clone()];
    let scope = Scope::default();
    let access = Access::new("sample.notes", Some(p.clone()), scope.lifetime());
    assert_eq!(access.current(), Some(&p));
    let roots = block_on(access.roots()).unwrap();
    assert_eq!(roots.len(), 3);
    assert!(roots[0].main && roots[0].path == p.root);
    assert!(!roots[1].main && roots[1].path == second.path().canonicalize().unwrap());
    assert_eq!(roots[2].path, nested);

    let main = block_on(access.inspect(&roots[0].id)).unwrap();
    let mobile = block_on(access.inspect(&roots[1].id)).unwrap();
    assert_ne!(main.repository_id, mobile.repository_id);
    assert_eq!(main.root_id, roots[0].id);
    assert_eq!(main.branch.as_deref(), Some("main"));
    assert_eq!(
        main.head.unwrap(),
        git(first.path(), &["rev-parse", "HEAD"])
    );
    assert!(!main.dirty);
    assert_eq!(mobile.head, None);
    assert_eq!(mobile.branch.as_deref(), Some("mobile"));
    assert_eq!(
        block_on(access.inspect(&roots[2].id)),
        Err(ReadError::NotRepository)
    );
    fs::write(second.path().join("untracked"), "fixture").unwrap();
    assert!(block_on(access.inspect(&roots[1].id)).unwrap().dirty);
}

#[test]
fn disambiguates_branch_and_annotated_tag_without_changing_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    git(path, &["init", "-q", "-b", "main"]);
    git(path, &["commit", "-q", "--allow-empty", "-m", "tagged"]);
    let tagged = git(path, &["rev-parse", "HEAD"]);
    git(path, &["tag", "-a", "qa", "-m", "qa"]);
    git(path, &["commit", "-q", "--allow-empty", "-m", "current"]);
    let current = git(path, &["rev-parse", "HEAD"]);
    git(path, &["branch", "qa"]);
    git(path, &["checkout", "-q", "--detach", &current]);

    let scope = Scope::default();
    let access = Access::new("sample.notes", Some(project(path)), scope.lifetime());
    let root = block_on(access.roots()).unwrap().remove(0);
    let repo = block_on(access.inspect(&root.id)).unwrap();
    assert_eq!(repo.branch, None);
    assert_eq!(repo.branches, ["main", "qa"]);
    assert_eq!(repo.tags, ["qa"]);
    let resolve = |revision| block_on(access.resolve(&root.id, revision));
    assert_eq!(
        resolve(Revision::Name("qa".into())),
        Err(ReadError::AmbiguousRevision)
    );
    let pinned = resolve(Revision::Tag("qa".into())).unwrap();
    assert_eq!(pinned.root_id, root.id);
    assert_eq!(pinned.repository_id, repo.repository_id);
    assert_eq!(pinned.commit, tagged);
    assert_eq!(
        resolve(Revision::Commit(tagged.clone())).unwrap().commit,
        tagged
    );
    assert_eq!(
        resolve(Revision::Branch("qa".into())).unwrap().commit,
        current
    );
    assert_eq!(resolve(Revision::Head).unwrap().commit, current);
    assert_eq!(
        resolve(Revision::Name("missing".into())),
        Err(ReadError::RevisionNotFound)
    );
    for name in ["--help", "main..qa", "main^{tree}", "main@{1}", "a\0b"] {
        assert_eq!(
            resolve(Revision::Name(name.into())),
            Err(ReadError::InvalidRevision),
            "{name:?}"
        );
    }
    assert_eq!(git(path, &["rev-parse", "HEAD"]), current);
    assert_eq!(git(path, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
}

#[test]
fn global_chat_foreign_handles_and_revoked_reads_never_fall_back_to_cwd() {
    let scope = Scope::default();
    let global = Access::new("sample.notes", None, scope.lifetime());
    assert!(global.current().is_none());
    assert_eq!(block_on(global.roots()), Err(ReadError::NoProject));

    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let p = project(dir.path());
    let first = Access::new("sample.notes", Some(p.clone()), scope.lifetime());
    let root = block_on(first.roots()).unwrap().remove(0);
    let next = Scope::default();
    for foreign in [
        Access::new(
            "sample.notes",
            Some(project(other.path())),
            scope.lifetime(),
        ),
        Access::new("sample.other", Some(p.clone()), scope.lifetime()),
        Access::new("sample.notes", Some(p), next.lifetime()),
    ] {
        assert_eq!(
            block_on(foreign.inspect(&root.id)),
            Err(ReadError::OutsideScope)
        );
        assert_eq!(
            block_on(foreign.resolve(&root.id, Revision::Head)),
            Err(ReadError::OutsideScope)
        );
    }
    let pending = first.inspect(&root.id);
    drop(scope);
    assert_eq!(block_on(pending), Err(ReadError::Revoked));
    assert_eq!(block_on(first.roots()), Err(ReadError::Revoked));
    assert_eq!(
        block_on(first.resolve(&root.id, Revision::Head)),
        Err(ReadError::Revoked)
    );
}

#[cfg(unix)]
#[test]
fn changing_a_directory_symlink_cannot_redirect_an_issued_handle() {
    use std::os::unix::fs::symlink;
    let main = tempfile::tempdir().unwrap();
    let approved = tempfile::tempdir().unwrap();
    let unrelated = tempfile::tempdir().unwrap();
    for path in [approved.path(), unrelated.path()] {
        git(path, &["init", "-q", "-b", "main"]);
    }
    let alias = main.path().join("source");
    symlink(approved.path(), &alias).unwrap();
    let mut p = project(main.path());
    p.extra_dirs = vec![alias.clone(), approved.path().into()];
    let scope = Scope::default();
    let access = Access::new("sample.notes", Some(p), scope.lifetime());
    let roots = block_on(access.roots()).unwrap();
    assert_eq!(roots.len(), 2);
    assert_eq!(roots[1].path, approved.path().canonicalize().unwrap());
    block_on(access.inspect(&roots[1].id)).unwrap();
    fs::remove_file(&alias).unwrap();
    symlink(unrelated.path(), alias).unwrap();
    assert!(block_on(access.inspect(&roots[1].id)).is_err());
}
