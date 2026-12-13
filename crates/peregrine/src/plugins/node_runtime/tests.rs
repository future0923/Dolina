use super::*;
use crate::extensions::{Library, catalog};
use std::{
    fs,
    sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn req(range: &str) -> NodeRuntime {
    NodeRuntime { node: range.into() }
}

fn fixture(version: &Version, dir: &Path) -> Result<()> {
    fs::create_dir(dir.join("bin")).unwrap();
    fs::create_dir_all(dir.join("lib/node_modules/npm/bin")).unwrap();
    fs::write(dir.join("lib/node_modules/npm/bin/npm-cli.js"), b"cli").unwrap();
    for file in if cfg!(windows) {
        ["bin/node.exe", "bin/npm.cmd"]
    } else {
        ["bin/node", "bin/npm"]
    } {
        let path = dir.join(file);
        fs::write(&path, version.to_string()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    Ok(())
}

fn offline(_: &Version, _: &Path) -> Result<()> {
    panic!("a matching local version must never trigger an installation")
}

fn draft(range: &str) -> catalog::PluginDraft {
    let source = tempfile::tempdir().unwrap();
    let manifest = serde_json::json!({
        "manifestVersion":1,"id":"example.runtime","name":"Runtime","version":"1.0.0",
        "execution":"declarative","api":"^1.6","runtime":{"node":range},
        "contributes":{"mcpServers":{"local":{"command":"node","args":["index.js"]}}}
    });
    fs::write(
        source.path().join("peregrine-plugin.json"),
        manifest.to_string(),
    )
    .unwrap();
    catalog::read_plugin(source.path()).unwrap()
}

#[test]
fn shipped_precedes_the_cache_and_unsupported_requirements_do_not_write() {
    let profile = tempfile::tempdir().unwrap();
    let bundle = (profile.path().join("shipped"), Version::new(24, 0, 1));
    let node = select(profile.path(), &req(">=24 <27"), Some(&bundle), offline).unwrap();
    assert_eq!(node.path, bundle.0);
    assert!(
        select(profile.path(), &req("99"), Some(&bundle), offline)
            .unwrap_err()
            .contains("99")
    );
    assert!(select(profile.path(), &req("*"), Some(&bundle), offline).is_err());
    assert_eq!(profile.path().read_dir().unwrap().count(), 0);
}

#[test]
fn same_major_is_published_only_once_and_different_majors_coexist() {
    if artifacts::available().is_empty() {
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let calls = AtomicUsize::new(0);
    let barrier = Barrier::new(5);
    let paths = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..5)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    select(root, &req("24"), None, |v, path| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(15));
                        fixture(v, path)
                    })
                    .unwrap()
                    .path
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(paths.iter().all(|p| p == &paths[0]));
    let older = select(root, &req("22"), None, fixture).unwrap();
    assert_ne!(older.path, paths[0]);
    assert_eq!(
        select(root, &req(">=22 <27"), None, offline).unwrap().path,
        paths[0]
    );
    let shipped = (root.join("bundle"), Version::new(26, 1, 0));
    assert_eq!(
        select(root, &req(">=22"), Some(&shipped), offline)
            .unwrap()
            .path,
        shipped.0
    );
    assert_eq!(
        select(root, &req("22"), Some(&shipped), offline)
            .unwrap()
            .path,
        older.path
    );
}

#[test]
fn interrupted_repair_never_publishes_partial_content_or_overwrites_live_files() {
    if artifacts::available().is_empty() {
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let version = req("24");
    let node = select(root, &version, None, fixture).unwrap();
    let path = node.path.clone();
    let npm = path
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("lib/node_modules/npm/bin/npm-cli.js");
    fs::write(&npm, b"bad").unwrap();
    assert!(
        select(root, &version, None, offline)
            .unwrap_err()
            .contains("正在使用")
    );
    drop(node);
    assert!(
        select(root, &version, None, |v, dir| {
            fixture(v, dir)?;
            Err("offline".into())
        })
        .unwrap_err()
        .contains("offline")
    );
    assert_eq!(fs::read(&npm).unwrap(), b"bad");
    drop(select(root, &version, None, fixture).unwrap());
    assert_eq!(fs::read(&npm).unwrap(), b"cli");
    fs::write(&path, b"broken").unwrap();
    assert!(select(root, &version, None, |_, _| Ok(())).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"broken");
    drop(select(root, &version, None, fixture).unwrap());
    assert!(fs::read_to_string(path).unwrap().starts_with("24."));
}

#[test]
fn garbage_collection_honors_use_grace_disabled_and_rollback_references() {
    if artifacts::available().is_empty() {
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let node = select(root, &req("24"), None, fixture).unwrap();
    let path = node.path.clone();
    let sibling = node.clone();
    drop(node);
    cache::collect(root, Duration::ZERO).unwrap();
    assert!(path.exists());
    drop(sibling);
    cleanup(root);
    assert!(path.exists());
    let mut plugin = draft("24").plugin;
    plugin.on = false;
    Library::update(root, |lib| {
        lib.plugins.push(plugin.clone());
        Ok(())
    })
    .unwrap();
    cache::collect(root, Duration::ZERO).unwrap();
    assert!(path.exists());
    Library::update(root, |lib| {
        lib.plugin_previous
            .insert(plugin.id.clone(), lib.plugins.pop().unwrap());
        Ok(())
    })
    .unwrap();
    cache::collect(root, Duration::ZERO).unwrap();
    assert!(path.exists());
    Library::update(root, |lib| {
        lib.plugin_previous.clear();
        Ok(())
    })
    .unwrap();
    cache::collect(root, Duration::ZERO).unwrap();
    assert!(!path.exists());
}

#[test]
fn unrecognized_directories_and_links_are_never_replaced_or_collected() {
    if artifacts::available().is_empty() {
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let v = artifacts::available()[0].clone();
    let parent = cache::directory(root).unwrap();
    let dir = parent.join(v.to_string());
    fs::create_dir(&dir).unwrap();
    let file = dir.join(".peregrine-integrity");
    fs::write(&file, b"unrelated").unwrap();
    assert!(
        cache::ensure(&parent, &v, offline)
            .unwrap_err()
            .contains("保留")
    );
    cache::collect(root, Duration::ZERO).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"unrelated");
    #[cfg(unix)]
    {
        fs::rename(&dir, root.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), &dir).unwrap();
        assert!(cache::ensure(&parent, &v, offline).is_err());
        cache::collect(root, Duration::ZERO).unwrap();
        assert_eq!(fs::read(file).unwrap(), b"unrelated");
    }
}
