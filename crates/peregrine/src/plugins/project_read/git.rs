//! Read an explicitly selected worktree only. Never use Git's parent-directory discovery.
use super::{Grant, digest, identity};
use peregrine_plugin_sdk::{Lifetime, project::*};
use smol::{Timer, future, io::AsyncReadExt, process::Command};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, ReadError>;
const REF_LIMIT: usize = 256;
const OUTPUT_LIMIT: u64 = 1024 * 1024;

pub(super) struct Local<'a> {
    grant: &'a Grant,
    grants: &'a [Grant],
    lifetime: &'a Lifetime,
    repository: Metadata,
    deadline: Instant,
}

#[derive(PartialEq)]
struct Metadata {
    id: String,
    // Pin the config that supplied the backlink for this query, not for the
    // lifetime of the repository. A config edit must not change its stable ID.
    module_config: Option<(PathBuf, String)>,
}

fn pointer(path: &Path) -> Result<String> {
    let metadata = path
        .symlink_metadata()
        .map_err(|_| ReadError::OutsideScope)?;
    if !metadata.is_file() || metadata.len() > 8192 {
        return Err(ReadError::OutsideScope);
    }
    fs::read_to_string(path).map_err(|_| ReadError::OutsideScope)
}

fn metadata(grant: &Grant, grants: &[Grant]) -> Result<Metadata> {
    grant.check()?;
    let mut module_config = None;
    let marker = grant.root.path.join(".git");
    let info = marker.symlink_metadata().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => ReadError::NotRepository,
        _ => ReadError::DirectoryUnavailable,
    })?;
    let metadata = if info.is_dir() {
        marker
    } else if info.is_file() {
        // A linked worktree has a reciprocal gitdir pointer. A random pointer into
        // a neighbouring project must not silently grant access to that project.
        let contents = pointer(&marker)?;
        let target = contents
            .trim_end()
            .strip_prefix("gitdir: ")
            .ok_or(ReadError::NotRepository)?;
        let dir = grant
            .root
            .path
            .join(target)
            .canonicalize()
            .map_err(|_| ReadError::DirectoryUnavailable)?;
        if dir.parent().is_some_and(|p| p.ends_with("worktrees")) && dir.join("commondir").is_file()
        {
            let backlink = pointer(&dir.join("gitdir"))?;
            if dir.join(backlink.trim_end()).canonicalize().ok().as_ref() != Some(&marker) {
                return Err(ReadError::OutsideScope);
            }
        } else {
            // Standard absorbed submodule. Both working directories must be
            // selected. Compare the resolved target against the literal modules
            // prefix so a symlink out of that tree cannot extend the grant.
            let parent = grants
                .iter()
                .find(|g| {
                    let modules = g.root.path.join(".git/modules");
                    g.root.path != grant.root.path
                        && grant.root.path.starts_with(&g.root.path)
                        && dir != modules
                        && dir.starts_with(modules)
                })
                .ok_or(ReadError::OutsideScope)?;
            parent.check()?;
            // A modules-shaped folder alone is not a superproject, and an
            // absorbed module has no separate common metadata directory.
            if !parent.root.path.join(".git/HEAD").is_file()
                || !matches!(dir.join("commondir").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(ReadError::OutsideScope);
            }
            let config = dir.join("config");
            let hash = digest(&[pointer(&config)?.as_bytes()]);
            module_config = Some((config, hash));
        }
        dir
    } else {
        return Err(ReadError::OutsideScope);
    };
    let identity = identity(&metadata).ok_or(ReadError::DirectoryUnavailable)?;
    let id = digest(&[
        grant.root.path.as_os_str().as_encoded_bytes(),
        metadata.as_os_str().as_encoded_bytes(),
        identity.as_bytes(),
    ]);
    Ok(Metadata { id, module_config })
}

impl<'a> Local<'a> {
    pub(super) fn open(
        grant: &'a Grant,
        grants: &'a [Grant],
        lifetime: &'a Lifetime,
    ) -> Result<Self> {
        let repo = Self {
            grant,
            grants,
            lifetime,
            repository: metadata(grant, grants)?,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        if let Some((config, _)) = &repo.repository.module_config {
            // Use Git's parser for quoting and whitespace, never follow includes
            // or accept a second value overriding the path we verified.
            let value = repo
                .run(&[
                    "config",
                    "--no-includes",
                    "--null",
                    "--file",
                    config.to_str().ok_or(ReadError::OutsideScope)?,
                    "--get-all",
                    "core.worktree",
                ])?
                .ok_or(ReadError::OutsideScope)?;
            let target = value
                .strip_suffix('\0')
                .filter(|s| !s.is_empty() && !s.contains('\0'))
                .ok_or(ReadError::OutsideScope)?;
            let base = config.parent().ok_or(ReadError::OutsideScope)?;
            if base.join(target).canonicalize().ok().as_ref() != Some(&grant.root.path) {
                return Err(ReadError::OutsideScope);
            }
        }
        Ok(repo)
    }

    pub(super) fn check(&self) -> Result<()> {
        if !self.lifetime.is_current() {
            return Err(ReadError::Revoked);
        }
        if self.repository != metadata(self.grant, self.grants)? {
            return Err(ReadError::OutsideScope);
        }
        if Instant::now() >= self.deadline {
            return Err(ReadError::TimedOut);
        }
        Ok(())
    }

    // A quiet lookup may return 1 for a missing ref or configuration key.
    fn run(&self, args: &[&str]) -> Result<Option<String>> {
        self.check()?;
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.grant.root.path)
            .env_clear()
            .env("PATH", agent_core::agent_path())
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .args([
                "--no-optional-locks",
                "--git-dir=.git",
                "--work-tree=.",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.untrackedCache=false",
                "-c",
                "core.preloadIndex=false",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|_| ReadError::GitUnavailable)?;
        let stdout = child.stdout.take().ok_or(ReadError::GitUnavailable)?;
        // This runs in the blocking pool, never on the GPUI thread. Bound output,
        // stop the process on revocation and do not relay arbitrary Git diagnostics.
        smol::block_on(future::or(
            async {
                let mut bytes = Vec::new();
                stdout
                    .take(OUTPUT_LIMIT + 1)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|_| ReadError::GitUnavailable)?;
                if bytes.len() as u64 > OUTPUT_LIMIT {
                    return Err(ReadError::TooLarge);
                }
                let status = child
                    .status()
                    .await
                    .map_err(|_| ReadError::GitUnavailable)?;
                match status.code() {
                    Some(0) => String::from_utf8(bytes)
                        .map(Some)
                        .map_err(|_| ReadError::GitUnavailable),
                    Some(1) => Ok(None),
                    _ => Err(ReadError::GitUnavailable),
                }
            },
            async {
                loop {
                    Timer::after(Duration::from_millis(50)).await;
                    if !self.lifetime.is_current() {
                        return Err(ReadError::Revoked);
                    }
                    if Instant::now() >= self.deadline {
                        return Err(ReadError::TimedOut);
                    }
                }
            },
        ))
    }

    fn required(&self, args: &[&str]) -> Result<String> {
        self.run(args)?.ok_or(ReadError::GitUnavailable)
    }

    fn refs(&self, namespace: &str) -> Result<(Vec<String>, bool)> {
        let result = self.required(&[
            "for-each-ref",
            &format!("--count={}", REF_LIMIT + 1),
            "--sort=refname",
            "--format=%(refname:strip=2)",
            namespace,
        ])?;
        let mut names = result.lines();
        let visible = names.by_ref().take(REF_LIMIT).map(str::to_owned).collect();
        Ok((visible, names.next().is_some()))
    }

    pub(super) fn inspect(&self) -> Result<Repository> {
        // Refuse repositories that would run an external clean/process filter on status.
        if self
            .run(&[
                "config",
                "--name-only",
                "--get-regexp",
                r"^filter\..*\.(clean|process)$",
            ])?
            .is_some()
        {
            return Err(ReadError::GitUnavailable);
        }
        let status = self.required(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-ahead-behind",
            "--no-renames",
            "--untracked-files=normal",
            "--ignore-submodules=all",
        ])?;
        let header = |key: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .ok_or(ReadError::GitUnavailable)
        };
        let head = header("# branch.oid ")?;
        let branch = header("# branch.head ")?;
        let (branches, branches_truncated) = self.refs("refs/heads/")?;
        let (tags, tags_truncated) = self.refs("refs/tags/")?;
        Ok(Repository {
            repository_id: self.repository.id.clone(),
            root_id: self.grant.root.id.clone(),
            head: (head != "(initial)").then(|| head.to_owned()),
            branch: (branch != "(detached)").then(|| branch.to_owned()),
            dirty: status.lines().any(|line| !line.starts_with("# ")),
            branches,
            branches_truncated,
            tags,
            tags_truncated,
        })
    }

    fn commit(&self, name: &str) -> Result<Option<String>> {
        self.run(&[
            "rev-parse",
            "--quiet",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ])
        .map(|value| value.map(|s| s.trim().to_owned()))
    }

    pub(super) fn resolve(&self, revision: Revision) -> Result<ResolvedRevision> {
        let commit = match &revision {
            Revision::Head => self.commit("HEAD")?,
            Revision::Commit(hash) => {
                if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(ReadError::InvalidRevision);
                }
                self.commit(hash)?
            }
            Revision::Branch(name) | Revision::Tag(name) | Revision::Name(name) => {
                if name.is_empty()
                    || name.len() > 1024
                    || name.starts_with('-')
                    || name.contains(['\0', ':', '^', '~', '?', '*', '[', '\\', ' '])
                    || name.contains("..")
                    || name.contains("@{")
                    || name.chars().any(char::is_control)
                    || name.split('/').any(|s| {
                        s.is_empty()
                            || s.starts_with('.')
                            || s.ends_with('.')
                            || s.ends_with(".lock")
                    })
                {
                    return Err(ReadError::InvalidRevision);
                }
                let branch = || self.commit(&format!("refs/heads/{name}"));
                let tag = || self.commit(&format!("refs/tags/{name}"));
                match revision {
                    Revision::Branch(_) => branch()?,
                    Revision::Tag(_) => tag()?,
                    _ => match (branch()?, tag()?) {
                        (Some(_), Some(_)) => return Err(ReadError::AmbiguousRevision),
                        (a, b) => a.or(b),
                    },
                }
            }
        }
        .ok_or(ReadError::RevisionNotFound)?;
        Ok(ResolvedRevision {
            root_id: self.grant.root.id.clone(),
            repository_id: self.repository.id.clone(),
            commit,
        })
    }
}
