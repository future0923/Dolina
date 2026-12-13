//! A mount owns the context, not the caller. No filesystem access while mounting/rendering.
use peregrine_plugin_sdk::{Lifetime, project::*};
use sha2::{Digest, Sha256};
use smol::{Timer, future, unblock};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

#[cfg(feature = "ui-test")]
pub mod fixture;
mod git;
mod references;
mod storage;
#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(crate) struct Access {
    plugin: &'static str,
    project: Option<Arc<Project>>,
    profile: PathBuf,
    lifetime: Lifetime,
    roots: Arc<OnceLock<Vec<Grant>>>,
}

#[derive(Clone)]
struct Grant {
    configured: PathBuf,
    root: ProjectRoot,
    // Replacing a directory at the same path also invalidates an outstanding grant.
    identity: Option<String>,
}

fn identity(path: &Path) -> Option<String> {
    let metadata = path.metadata().ok().filter(|m| m.is_dir())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(format!("{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    Some(format!("{:?}", metadata.created().ok()))
}

fn digest(fields: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    format!("{:x}", hash.finalize())
}

impl Grant {
    fn check(&self) -> Result<(), ReadError> {
        let Some(original) = self.identity.as_ref() else {
            return Err(ReadError::DirectoryUnavailable);
        };
        let path = self
            .configured
            .canonicalize()
            .map_err(|_| ReadError::DirectoryUnavailable)?;
        if path != self.root.path || identity(&path).as_ref() != Some(original) {
            return Err(ReadError::OutsideScope);
        }
        Ok(())
    }
}

impl Access {
    pub(crate) fn new(
        plugin: &'static str,
        project: Option<Project>,
        lifetime: Lifetime,
    ) -> Arc<Self> {
        Arc::new(Self {
            plugin,
            project: project.map(Arc::new),
            profile: crate::extensions::root(),
            lifetime,
            roots: Arc::default(),
        })
    }

    fn directories(&self) -> Result<&[Grant], ReadError> {
        let project = self.project.as_ref().ok_or(ReadError::NoProject)?;
        if !project.root.is_absolute() {
            return Err(ReadError::OutsideScope);
        }
        Ok(self.roots.get_or_init(|| {
            let mut seen = HashSet::new();
            // A checkout moved away and replaced at the same path is a different
            // project. Never reuse its snapshot namespace or saved directory keys.
            let project_identity = identity(&project.root);
            std::iter::once(&project.root)
                .chain(&project.extra_dirs)
                .enumerate()
                .filter(|(_, path)| path.is_absolute())
                .filter_map(|(index, configured)| {
                    let path = configured
                        .canonicalize()
                        .unwrap_or_else(|_| configured.clone());
                    if !seen.insert(path.clone()) {
                        return None;
                    }
                    let identity = identity(&path);
                    let key = digest(&[
                        self.plugin.as_bytes(),
                        project.root.as_os_str().as_encoded_bytes(),
                        project_identity.as_deref().unwrap_or_default().as_bytes(),
                        path.as_os_str().as_encoded_bytes(),
                        identity.as_deref().unwrap_or_default().as_bytes(),
                    ]);
                    Some(Grant {
                        configured: configured.clone(),
                        root: ProjectRoot {
                            id: RootId::new(key, self.lifetime.clone()),
                            path,
                            main: index == 0,
                            available: identity.is_some(),
                        },
                        identity,
                    })
                })
                .collect()
        }))
    }

    // A different process can switch a plugin off and back on while its old
    // page is open. Refresh the parent scope, then check this *mount's* token.
    fn check_mount(&self) -> Result<(), ReadError> {
        super::refresh_mount(&self.profile, self.plugin);
        self.lifetime
            .is_current()
            .then_some(())
            .ok_or(ReadError::Revoked)
    }

    fn query<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Access) -> Result<T, ReadError> + Send + 'static,
    ) -> Read<T> {
        let access = self.clone();
        Box::pin(async move {
            let lifetime = access.lifetime.clone();
            if !lifetime.is_current() {
                return Err(ReadError::Revoked);
            }
            let read = unblock(move || {
                access.check_mount()?;
                let result = work(&access);
                access.check_mount()?;
                result
            });
            let result = future::or(read, async {
                Timer::after(Duration::from_secs(6)).await;
                Err(ReadError::TimedOut)
            })
            .await;
            if !lifetime.is_current() {
                return Err(ReadError::Revoked);
            }
            result
        })
    }

    fn repository<T: Send + 'static>(
        &self,
        id: &RootId,
        read: impl FnOnce(&git::Local) -> Result<T, ReadError> + Send + 'static,
    ) -> Read<T> {
        let id = id.clone();
        self.query(move |access| {
            let directories = access.directories()?;
            let grant = directories
                .iter()
                .find(|g| g.root.id == id)
                .ok_or(ReadError::OutsideScope)?;
            let repo = git::Local::open(grant, directories, &access.lifetime)?;
            let value = read(&repo)?;
            repo.check()?;
            Ok(value)
        })
    }
}

impl Projects for Access {
    fn current(&self) -> Option<&Project> {
        self.project
            .as_deref()
            .filter(|_| self.lifetime.is_current())
    }

    fn roots(&self) -> Read<Vec<ProjectRoot>> {
        self.query(|access| {
            Ok(access
                .directories()?
                .iter()
                .map(|g| g.root.clone())
                .collect())
        })
    }
}

impl Git for Access {
    fn inspect(&self, root: &RootId) -> Read<Repository> {
        self.repository(root, |repo| repo.inspect())
    }

    fn resolve(&self, root: &RootId, revision: Revision) -> Read<ResolvedRevision> {
        self.repository(root, move |repo| repo.resolve(revision))
    }
}
