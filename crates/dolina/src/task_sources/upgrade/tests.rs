use super::*;
use crate::extensions::catalog;

fn signed(root: &Path, version: &str, epoch: u64) -> Plugin {
    signed_package(root, version, epoch, false)
}

fn signed_package(root: &Path, version: &str, epoch: u64, native: bool) -> Plugin {
    let dir = root.join(version);
    fs::create_dir_all(&dir).unwrap();
    let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/incident-desk");
    catalog::copy_tree(&sample, &dir).unwrap();
    let path = dir.join("dolina-plugin.json");
    let mut manifest = read::<Value>(&path, 256 * 1024).unwrap();
    manifest["capabilities"] = json!(["network"]);
    manifest["version"] = json!(version);
    if native {
        manifest["execution"] = json!("native");
        manifest.as_object_mut().unwrap().remove("main");
        manifest["files"] = json!([]);
        for file in ["main.mjs", "sdk.mjs"] {
            fs::remove_file(dir.join(file)).unwrap();
        }
    }
    fs::write(path, manifest.to_string()).unwrap();
    desktop::sign_fixture(&dir);
    let draft = catalog::read_plugin(&dir).unwrap();
    let mut plugin = draft.plugin;
    plugin.dir = dir;
    plugin.desktop = draft.desktop;
    let review = plugin.review_mut().unwrap();
    review.storage = Some("isolate".into());
    for view in &review.manifest.contributes.views {
        review.approved_views.insert(view.id.clone(), view.clone());
        review.view_epochs.insert(view.id.clone(), epoch);
    }
    plugin
}

#[test]
fn signed_upgrade_preserves_only_login_and_never_revives_revoked_grants() {
    check_login_migration(false);
    check_login_migration(true);
}

fn check_login_migration(native_package: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let old = signed(&root, "1.0.0", 2);
    let new = signed_package(&root, "1.0.1", 3, native_package);
    assert_eq!(new.worker.is_none(), native_package);
    assert_eq!(new.native_tasks.is_some(), native_package);
    let (a, b) = compatible(&old, &new).unwrap();
    let view = &b.approved_views["incidents"];
    let mut live = Library::default();
    live.revision = 3;
    live.plugins.push(new.clone());
    extensions::write_json(&root.join("library.json"), &live).unwrap();
    let path = connection_directory(&root, "isolate", view, &root).join("connection.json");
    let mut cfg = Config {
        account: "tester".into(),
        url: "https://fixture.invalid/".into(),
        revision: "unchanged-secret-reference".into(),
        allow_write: true,
        write_id: "42".into(),
        adapter: Some(native::marker("login-v1", &a.digest, 2)),
        ..Default::default()
    };
    store(&path, &cfg).unwrap();
    let saved = || read::<Config>(&path, 65536).unwrap();
    let apply = |epoch, rev| migrate(&root, &new, a, b, view, epoch, rev).unwrap();
    apply(3, "login-v2");
    assert_eq!(saved().adapter, cfg.adapter);
    apply(4, "login-v1");
    assert_eq!(saved().adapter, cfg.adapter);
    cfg.adapter = Some(native::marker("login-v1", &a.digest, 1));
    store(&path, &cfg).unwrap();
    apply(3, "login-v1");
    assert_eq!(saved().adapter, cfg.adapter);
    cfg.adapter = Some(native::marker("login-v1", &a.digest, 2));
    store(&path, &cfg).unwrap();
    apply(3, "login-v1");
    let current = saved();
    assert_eq!(
        current.adapter,
        Some(native::marker("login-v1", &b.digest, 3))
    );
    assert_eq!(current.revision, cfg.revision);
    assert_eq!(current.account, cfg.account);
    assert_eq!(current.url, cfg.url);
    assert!(!current.allow_write && current.write_id.is_empty());
    let third = signed_package(&root, "1.1.0", 4, native_package);
    let (second, next) = compatible(&new, &third).unwrap();
    live.revision = 4;
    live.plugins = vec![third.clone()];
    extensions::write_json(&root.join("library.json"), &live).unwrap();
    migrate(&root, &third, second, next, view, 4, "login-v1").unwrap();
    assert_eq!(
        saved().adapter,
        Some(native::marker("login-v1", &next.digest, 4))
    );
    assert_eq!(saved().revision, cfg.revision);
    fs::remove_file(&path).unwrap();
    migrate(&root, &third, second, next, view, 4, "login-v1").unwrap();
    assert!(!path.exists());
}

#[test]
fn reject_changed_trust_scope_permissions_and_downgrade() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let old = signed(&root, "1.0.0", 1);
    let new = signed(&root, "1.0.1", 2);
    assert!(compatible(&old, &new).is_some());
    assert!(compatible(&new, &old).is_none());
    let reject = |edit: fn(&mut Plugin)| {
        let mut candidate = new.clone();
        edit(&mut candidate);
        assert!(compatible(&old, &candidate).is_none());
    };
    reject(|p| p.on = false);
    reject(|p| p.id.push_str("-other"));
    reject(|p| p.desktop = None);
    reject(|p| {
        p.scope = PluginScope::Project {
            root: "/elsewhere".into(),
        }
    });
    reject(|p| p.worker.as_mut().unwrap().storage = Some("fresh".into()));
    reject(|p| p.worker.as_mut().unwrap().approved_views.clear());
    reject(|p| p.worker.as_mut().unwrap().manifest.capabilities.clear());
    reject(|p| {
        p.worker
            .as_mut()
            .unwrap()
            .manifest
            .capabilities
            .insert(dolina_plugin_api::Capability::Storage);
    });
    reject(|p| p.worker.as_mut().unwrap().observe = true);
    reject(|p| {
        p.worker
            .as_mut()
            .unwrap()
            .manifest
            .contributes
            .views
            .clear()
    });
    let proof = old.dir.join("native/desktop.json");
    let original = fs::read(&proof).unwrap();
    fs::copy(new.dir.join("native/desktop.json"), &proof).unwrap();
    assert!(compatible(&old, &new).is_none());
    fs::write(proof, original).unwrap();
    fs::write(new.dir.join("main.mjs"), "changed").unwrap();
    assert!(compatible(&old, &new).is_none());
}
