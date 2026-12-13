//! Only snapshots explicitly staged for this profile, plugin and project.
//! No legacy installation folders, open databases or business schemas here.
use super::{Access, Grant};
use peregrine_plugin_sdk::{
    project::{Read, ReadError},
    storage::{SnapshotReader, SnapshotSource},
};
use std::{
    fs, io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    file: (u64, u64),
}

fn stamp(path: &Path) -> Result<Stamp, ReadError> {
    let canonical = path.canonicalize().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => ReadError::SnapshotMissing,
        _ => ReadError::DirectoryUnavailable,
    })?;
    if canonical != path {
        return Err(ReadError::OutsideScope);
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| ReadError::SnapshotChanged)?;
    if !metadata.is_file() {
        return Err(ReadError::OutsideScope);
    }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    if metadata.nlink() != 1 {
        return Err(ReadError::OutsideScope);
    }
    Ok(Stamp {
        size: metadata.len(),
        modified: metadata
            .modified()
            .map_err(|_| ReadError::SnapshotChanged)?,
        #[cfg(unix)]
        file: (metadata.dev(), metadata.ino()),
    })
}

impl Access {
    pub(super) fn snapshot_path(&self, root: &Grant, name: &str) -> Result<PathBuf, ReadError> {
        if !peregrine_plugin_sdk::valid_id(name)
            || !super::super::manifest::namespace_id(self.plugin)
        {
            return Err(ReadError::OutsideScope);
        }
        let base = self
            .profile
            .canonicalize()
            .map_err(|_| ReadError::SnapshotMissing)?;
        Ok(base
            .join("native-data")
            .join(self.plugin)
            .join("projects")
            .join(root.root.id.key())
            .join("snapshots")
            .join(name))
    }
}

impl SnapshotSource for Access {
    fn visit(&self, name: &str, reader: SnapshotReader) -> Read<()> {
        let name = name.to_owned();
        self.query(move |access| {
            let grant = access
                .directories()?
                .first()
                .filter(|g| g.root.main)
                .ok_or(ReadError::NoProject)?;
            grant.check()?;
            let path = access.snapshot_path(grant, &name)?;
            let before = stamp(&path)?;
            if !access.lifetime.is_current() {
                return Err(ReadError::Revoked);
            }
            catch_unwind(AssertUnwindSafe(|| reader(&path, &grant.root.path)))
                .map_err(|_| ReadError::ReaderFailed)?;
            grant.check()?;
            if stamp(&path).ok().as_ref() != Some(&before) {
                return Err(ReadError::SnapshotChanged);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{Card, Manifest, RUNTIMES, Runtime};
    use peregrine_plugin_sdk::{
        Scope,
        project::{Git, Project, Projects},
        storage::Storage,
    };
    use smol::block_on;
    use std::sync::{Arc, OnceLock};

    fn context(scope: &Scope, profile: &Path, plugin: &'static str, root: &Path) -> Arc<Access> {
        let project = Project {
            name: "same name".into(),
            root: root.into(),
            extra_dirs: vec![],
        };
        let mut access = Access::new(plugin, Some(project), scope.lifetime());
        Arc::get_mut(&mut access).unwrap().profile = profile.to_owned();
        access
    }

    fn with_mount(test: impl FnOnce(Arc<Access>, PathBuf)) {
        static PLUGIN: Manifest = Manifest {
            id: "sample.reader",
            name: "Reader",
            api: "^1",
            requires: &[],
            provides: &[],
            apply: |_| Ok(()),
            card: Card::BLANK,
        };
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let mut runtime = Runtime::new(&base, false, &[&PLUGIN]);
        runtime.refresh();
        let scope = Scope::child(&runtime.active().next().unwrap().1.lifetime.lifetime());
        RUNTIMES.lock().unwrap().insert(base.clone(), runtime);
        let access = context(&scope, &base, PLUGIN.id, &base);
        test(access, base.join("plugins.json"));
        RUNTIMES.lock().unwrap().remove(&base);
    }

    #[test]
    fn external_reactivation_revokes_the_old_git_handle() {
        with_mount(|access, config| {
            let root = block_on(access.roots()).unwrap().remove(0);
            let pending = access.inspect(&root.id);
            fs::write(
                config,
                r#"{"v":1,"builtin":{"sample.reader":{"enabled":true,"activation":2}}}"#,
            )
            .unwrap();
            assert_eq!(block_on(pending), Err(ReadError::Revoked));
            assert!(access.current().is_none());
        });
    }

    #[test]
    fn external_disable_blocks_snapshot_entry_and_discards_in_flight_results() {
        const DISABLED: &str = r#"{"v":1,"builtin":{"sample.reader":{"enabled":false}}}"#;
        for during_read in [false, true] {
            with_mount(|access, config| {
                let snapshot = access
                    .snapshot_path(&access.directories().unwrap()[0], "notes.db")
                    .unwrap();
                fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
                fs::write(snapshot, "fixture").unwrap();
                if !during_read {
                    fs::write(&config, DISABLED).unwrap();
                }
                let called = Arc::new(OnceLock::new());
                let flag = called.clone();
                let read = Storage::new(access.clone()).read_snapshot("notes.db", move |_, _| {
                    flag.set(()).unwrap();
                    fs::write(config, DISABLED).unwrap();
                    42
                });
                assert_eq!(block_on(read), Err(ReadError::Revoked));
                assert_eq!(called.get().is_some(), during_read);
                assert!(access.current().is_none());
            });
        }
    }

    #[test]
    fn snapshots_isolate_plugins_profiles_projects_and_mounts() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("project");
        fs::create_dir(&project).unwrap();
        let scope = Scope::default();
        let access = context(&scope, &base, "sample.alpha", &project);
        let store = Storage::new(access.clone());
        let snapshot = access
            .snapshot_path(&access.directories().unwrap()[0], "notes.db")
            .unwrap();
        assert_eq!(
            block_on(store.read_snapshot("../notes.db", |_, _| ())),
            Err(ReadError::OutsideScope)
        );
        assert_eq!(
            block_on(store.read_snapshot("notes.db", |_, _| ())),
            Err(ReadError::SnapshotMissing)
        );
        assert!(!snapshot.parent().unwrap().exists());
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        fs::write(&snapshot, "fixture").unwrap();
        let (data, path) = block_on(store.read_snapshot("notes.db", |db, project| {
            (fs::read_to_string(db).unwrap(), project.to_owned())
        }))
        .unwrap();
        assert_eq!(path, project);
        assert_eq!(data, "fixture");
        for other in [
            context(&scope, &base, "sample.beta", &project),
            context(&scope, &base, "sample.alpha", &base),
            context(&scope, &project, "sample.alpha", &project),
        ] {
            assert_eq!(
                block_on(Storage::new(other).read_snapshot("notes.db", |_, _| ())),
                Err(ReadError::SnapshotMissing)
            );
        }
        let pending = store.read_snapshot("notes.db", |_, _| ());
        drop(scope);
        assert_eq!(block_on(pending), Err(ReadError::Revoked));
    }

    #[cfg(unix)]
    #[test]
    fn remounting_a_replaced_project_does_not_inherit_its_snapshots() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("same-path");
        fs::create_dir(&project).unwrap();
        let scope = Scope::default();
        let mount = || context(&scope, &base, "sample.alpha", &project);
        let first = mount();
        let snapshot = first
            .snapshot_path(&first.directories().unwrap()[0], "notes.db")
            .unwrap();
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        fs::write(&snapshot, "first project").unwrap();
        let read = |access| {
            block_on(
                Storage::new(access)
                    .read_snapshot("notes.db", |db, _| fs::read_to_string(db).unwrap()),
            )
        };
        assert_eq!(read(mount()).unwrap(), "first project");
        fs::rename(&project, base.join("old-project")).unwrap();
        fs::create_dir(&project).unwrap();
        assert_eq!(read(first), Err(ReadError::OutsideScope));
        assert_eq!(read(mount()), Err(ReadError::SnapshotMissing));
        assert_eq!(fs::read_to_string(snapshot).unwrap(), "first project");
    }

    #[cfg(unix)]
    #[test]
    fn reject_links_and_discard_a_projection_if_its_snapshot_was_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let scope = Scope::default();
        let access = context(&scope, &base, "sample.alpha", &base);
        let store = Storage::new(access.clone());
        let snapshot = access
            .snapshot_path(&access.directories().unwrap()[0], "notes.db")
            .unwrap();
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        let target = base.join("private");
        fs::write(&target, "outside").unwrap();
        std::os::unix::fs::symlink(&target, &snapshot).unwrap();
        assert_eq!(
            block_on(store.read_snapshot("notes.db", |_, _| ())),
            Err(ReadError::OutsideScope)
        );
        fs::remove_file(&snapshot).unwrap();
        fs::hard_link(&target, &snapshot).unwrap();
        assert_eq!(
            block_on(store.read_snapshot("notes.db", |_, _| ())),
            Err(ReadError::OutsideScope)
        );
        fs::remove_file(&snapshot).unwrap();
        fs::write(&snapshot, "initial").unwrap();
        let read = store.read_snapshot("notes.db", move |file, _| {
            fs::rename(&target, file).unwrap();
            1
        });
        assert_eq!(block_on(read), Err(ReadError::SnapshotChanged));
    }
}
