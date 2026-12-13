use super::{Access, digest};
use peregrine_plugin_sdk::{
    project::{Read, ReadError},
    references::{Identity, Source},
};

impl Source for Access {
    fn identity(&self) -> Read<Identity> {
        self.query(|access| {
            let main = access
                .directories()?
                .first()
                .filter(|g| g.root.main)
                .ok_or(ReadError::NoProject)?;
            main.check()?;
            let profile = access
                .profile
                .canonicalize()
                .map_err(|_| ReadError::DirectoryUnavailable)?;
            let profile_identity =
                super::identity(&profile).ok_or(ReadError::DirectoryUnavailable)?;
            Ok(Identity {
                owner: access.plugin,
                project_id: digest(&[
                    profile.as_os_str().as_encoded_bytes(),
                    profile_identity.as_bytes(),
                    main.root.id.key().as_bytes(),
                ]),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peregrine_plugin_sdk::{
        Scope,
        project::Project,
        references::{Kind, References},
    };
    use smol::block_on;
    use std::{path::Path, sync::Arc};

    const NOTE: Kind = Kind {
        name: "note",
        version: 1,
    };

    fn references(scope: &Scope, profile: &Path, owner: &'static str, root: &Path) -> References {
        let project = Project {
            name: "同名项目".into(),
            root: root.into(),
            extra_dirs: vec![],
        };
        let mut access = Access::new(owner, Some(project), scope.lifetime());
        Arc::get_mut(&mut access).unwrap().profile = profile.into();
        References::new(access)
    }

    #[test]
    fn links_survive_remount_but_not_different_projects_profiles_or_plugin_owners() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let (a, b) = (a.path(), b.path());
        let scope = Scope::default();
        let original = references(&scope, a, "sample.notes", b);
        let link = block_on(original.issue(NOTE, "opaque-key".into(), "标题".into())).unwrap();
        drop(scope);
        assert_eq!(
            block_on(original.resolve(&link, NOTE)),
            Err(ReadError::Revoked)
        );
        let fresh = Scope::default();
        let current = references(&fresh, a, "sample.notes", b);
        assert_eq!(block_on(current.resolve(&link, NOTE)), Ok("opaque-key"));
        for foreign in [
            references(&fresh, b, "sample.notes", b),
            references(&fresh, a, "sample.notes", a),
            references(&fresh, a, "sample.tasks", b),
        ] {
            assert_eq!(
                block_on(foreign.resolve(&link, NOTE)),
                Err(ReadError::OutsideScope)
            );
        }
    }

    #[test]
    fn invalid_routes_are_rejected_before_any_snapshot_read() {
        let dir = tempfile::tempdir().unwrap();
        let scope = Scope::default();
        let refs = references(&scope, dir.path(), "sample.notes", dir.path());
        let mut link = block_on(refs.issue(NOTE, "opaque-key".into(), "标题".into())).unwrap();
        let open = |link: &_| block_on(refs.read_snapshot(link, NOTE, "missing", |_, _, _| ()));
        assert_eq!(open(&link), Err(ReadError::SnapshotMissing));
        link.version = 2;
        assert_eq!(open(&link), Err(ReadError::UnsupportedVersion));
        link.version = 1;
        link.kind = "delete".into();
        assert_eq!(open(&link), Err(ReadError::InvalidReference));
        link.kind = NOTE.name.into();
        link.resource = "x".repeat(4097);
        assert_eq!(open(&link), Err(ReadError::TooLarge));
    }
}
