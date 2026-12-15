//! Context-bound read handles for trusted plugins. A display path is never a grant.
use crate::Lifetime;
use std::{future::Future, path::PathBuf, pin::Pin};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    pub root: PathBuf,
    pub extra_dirs: Vec<PathBuf>,
}

/// The host also checks the grant against its own directory snapshot on every use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootId {
    key: String,
    lifetime: Lifetime,
}

impl RootId {
    pub fn new(key: String, lifetime: Lifetime) -> Self {
        Self { key, lifetime }
    }

    /// Stable within a plugin and project. Storing this key does not retain access.
    pub fn key(&self) -> &str {
        &self.key
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRoot {
    pub id: RootId,
    pub path: PathBuf,
    pub main: bool,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub repository_id: String,
    pub root_id: RootId,
    /// None for a repository with no commits.
    pub head: Option<String>,
    /// None for detached HEAD.
    pub branch: Option<String>,
    pub dirty: bool,
    pub branches: Vec<String>,
    pub branches_truncated: bool,
    pub tags: Vec<String>,
    pub tags_truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Revision {
    Head,
    /// Match a local branch or tag, failing on an ambiguous short name.
    Name(String),
    Branch(String),
    Tag(String),
    Commit(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRevision {
    pub repository_id: String,
    pub root_id: RootId,
    pub commit: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    NoProject,
    Revoked,
    OutsideScope,
    DirectoryUnavailable,
    SnapshotMissing,
    SnapshotChanged,
    ReaderFailed,
    InvalidReference,
    UnsupportedVersion,
    NotRepository,
    GitUnavailable,
    InvalidRevision,
    AmbiguousRevision,
    RevisionNotFound,
    TimedOut,
    TooLarge,
}

pub type Read<T> = Pin<Box<dyn Future<Output = Result<T, ReadError>> + Send + 'static>>;

pub trait Projects: Send + Sync {
    /// The focused conversation's snapshot. Global chat has no project.
    fn current(&self) -> Option<&Project>;
    /// Canonical, distinct directories in project order. No recursive discovery.
    fn roots(&self) -> Read<Vec<ProjectRoot>>;
}

pub trait Git: Send + Sync {
    /// Local only. No fetch, checkout or change to the user's index.
    fn inspect(&self, root: &RootId) -> Read<Repository>;
    fn resolve(&self, root: &RootId, revision: Revision) -> Read<ResolvedRevision>;
}
