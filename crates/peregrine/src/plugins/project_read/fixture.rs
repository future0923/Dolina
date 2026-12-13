//! Test-only composition for plugin authors. Cannot target an installed profile.
use super::Access;
use peregrine_plugin_sdk::{
    Scope,
    project::{Git, Project, Projects, ReadError},
    references::References,
    storage::Storage,
};
use std::{path::PathBuf, sync::Arc};

pub struct NativeFixture {
    pub projects: Arc<dyn Projects>,
    pub git: Arc<dyn Git>,
    pub storage: Storage,
    pub references: References,
    access: Arc<Access>,
    _scope: Scope,
    _profile: tempfile::TempDir,
}

impl NativeFixture {
    /// Create a new scope. Dropping it revokes outstanding handles and removes its profile.
    pub fn new(plugin: &'static str, project: Option<Project>) -> std::io::Result<Self> {
        let profile = tempfile::tempdir()?;
        let scope = Scope::default();
        let access = Arc::new(Access {
            plugin,
            project: project.map(Arc::new),
            profile: profile.path().canonicalize()?,
            lifetime: scope.lifetime(),
            roots: Arc::default(),
        });
        Ok(Self {
            projects: access.clone(),
            git: access.clone(),
            storage: Storage::new(access.clone()),
            references: References::new(access.clone()),
            access,
            _scope: scope,
            _profile: profile,
        })
    }

    /// The fixture writer may seed a private snapshot before handing it to a reader.
    pub fn snapshot_path(&self, name: &str) -> Result<PathBuf, ReadError> {
        let grant = self
            .access
            .directories()?
            .first()
            .ok_or(ReadError::NoProject)?;
        grant.check()?;
        let path = self.access.snapshot_path(grant, name)?;
        std::fs::create_dir_all(path.parent().unwrap())
            .map_err(|_| ReadError::DirectoryUnavailable)?;
        Ok(path)
    }
}
