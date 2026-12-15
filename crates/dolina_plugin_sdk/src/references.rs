//! Versioned, read-only resource links. Saved links identify data, never authority.
use crate::{
    project::{Read, ReadError},
    storage::{SnapshotSource, Storage},
    valid_id,
};
use std::{path::Path, sync::Arc};

/// Names are local to the owning plugin. The resolver supplies its expected format.
#[derive(Clone, Copy)]
pub struct Kind {
    pub name: &'static str,
    pub version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub owner: String,
    pub project_id: String,
    pub kind: String,
    pub version: u32,
    /// Plugin-defined locator. Never include credentials, logs or attachment bytes.
    pub resource: String,
    /// Display only. Must never be used to find the resource.
    pub summary: String,
}

pub struct Identity {
    pub owner: &'static str,
    pub project_id: String,
}

pub trait Source: SnapshotSource {
    /// Resolve against the current mount, never a path supplied by a saved link.
    fn identity(&self) -> Read<Identity>;
}

#[derive(Clone)]
pub struct References {
    source: Arc<dyn Source>,
    storage: Storage,
}

fn validate(kind: Kind, resource: &str, summary: &str) -> Result<(), ReadError> {
    if !valid_id(kind.name)
        || kind.version == 0
        || resource.trim().is_empty()
        || resource.contains('\0')
        || summary.chars().any(char::is_control)
    {
        return Err(ReadError::InvalidReference);
    }
    if resource.len() > 4096 || summary.len() > 1024 {
        return Err(ReadError::TooLarge);
    }
    Ok(())
}

impl References {
    pub fn new(source: Arc<impl Source + 'static>) -> Self {
        Self {
            storage: Storage::new(source.clone()),
            source,
        }
    }

    pub async fn issue(
        &self,
        kind: Kind,
        resource: String,
        summary: String,
    ) -> Result<Reference, ReadError> {
        validate(kind, &resource, &summary)?;
        let identity = self.source.identity().await?;
        Ok(Reference {
            owner: identity.owner.into(),
            project_id: identity.project_id,
            kind: kind.name.into(),
            version: kind.version,
            resource,
            summary,
        })
    }

    /// Validate both the current project and the caller's expected format before decoding.
    pub async fn resolve<'a>(
        &self,
        reference: &'a Reference,
        expected: Kind,
    ) -> Result<&'a str, ReadError> {
        let identity = self.source.identity().await?;
        if reference.owner != identity.owner || reference.project_id != identity.project_id {
            return Err(ReadError::OutsideScope);
        }
        if reference.kind != expected.name {
            return Err(ReadError::InvalidReference);
        }
        if reference.version != expected.version {
            return Err(ReadError::UnsupportedVersion);
        }
        validate(expected, &reference.resource, &reference.summary)?;
        Ok(&reference.resource)
    }

    /// Keep validation and access on the same host handle. Recheck the mount when
    /// reading; a link resolved earlier cannot be used to bypass revocation.
    pub async fn read_snapshot<T: Send + Sync + 'static>(
        &self,
        reference: &Reference,
        expected: Kind,
        name: &str,
        read: impl FnOnce(&Path, &Path, &str) -> T + Send + 'static,
    ) -> Result<T, ReadError> {
        let resource = self.resolve(reference, expected).await?.to_owned();
        self.storage
            .read_snapshot(name, move |path, root| read(path, root, &resource))
            .await
    }
}
