//! Publisher → local picker → immutable reviewed snapshot. No model, network
//! or user profile is used, and the package's script must never run.
use super::*;
use crate::plugins::{manifest::FILE, worker};
use serde_json::json;

fn pack(source: &Path, manifest: &Value, archive: &Path) {
    fs::write(source.join(FILE), manifest.to_string()).unwrap();
    publish(source, archive);
}

fn publish(source: &Path, archive: &Path) {
    if archive.exists() {
        fs::remove_file(archive).unwrap();
    }
    worker::dev(["pack".into(), source.into(), archive.into()].into_iter()).unwrap();
}

fn signed(manifest: Value, archive: &Path) {
    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join(FILE), manifest.to_string()).unwrap();
    fs::write(
        source.path().join("main.mjs"),
        "throw Error('must not run')",
    )
    .unwrap();
    crate::plugins::desktop::sign_fixture(source.path());
    publish(source.path(), archive);
}

fn current(root: &Path) -> Plugin {
    let mut state = Library::load(root).unwrap();
    assert_eq!(state.plugins.len(), 1);
    state.plugins.pop().unwrap()
}

#[test]
fn local_service_update_is_frozen_during_review_and_recovers_without_the_archive() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let source = tempfile::tempdir().unwrap();
    let archive = root.join("local service.dolina");
    let mut spec = json!({
        "manifestVersion":1, "id":"example.archive", "name":"Local service",
        "api":"^1.6","execution":"declarative","version":"1.0.0",
        "files":["bin/tool","service"], "executables":["bin/tool"],
        "contributes":{"mcpServers":{"fixture":{"command":"${PLUGIN_ROOT}/service"}}}
    });
    fs::create_dir(source.path().join("bin")).unwrap();
    fs::write(source.path().join("bin/tool"), "test").unwrap();
    fs::write(source.path().join("service"), "first").unwrap();
    pack(source.path(), &spec, &archive);
    let initial = plugin_source(archive.to_str().unwrap()).unwrap();
    install_plugin(root, initial).unwrap();
    let first = current(root);
    #[cfg(unix)]
    for name in ["bin/tool", "service"] {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = first
            .dir
            .join(name)
            .metadata()
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o100, 0);
    }
    spec["version"] = json!("2.0.0");
    fs::write(source.path().join("service"), "second").unwrap();
    pack(source.path(), &spec, &archive);
    let preview = update_source(&first).unwrap();
    fs::write(&archive, "replaced after review").unwrap();
    install_plugin(root, preview).unwrap();
    let second = current(root);
    assert_eq!(second.version, "2.0.0");
    assert_eq!(fs::read(second.dir.join("service")).unwrap(), b"second");
    assert!(update_source(&second).is_err());
    assert_eq!(current(root).dir, second.dir);
    fs::remove_file(&archive).unwrap();
    assert!(rollback_source_at(root, &first).is_err());
    let old = rollback_source_at(root, &second).unwrap();
    install_plugin(root, old).unwrap();
    let restored = current(root);
    assert_eq!(restored.version, "1.0.0");
    assert_eq!(fs::read(restored.dir.join("service")).unwrap(), b"first");
    uninstall_plugin(root, &restored).unwrap();
    let state = Library::load(root).unwrap();
    assert!(state.plugins.is_empty() && state.plugin_previous.is_empty() && state.mcp.is_empty());
}

#[test]
fn local_worker_archive_requires_permissions_and_an_unchanged_reviewed_snapshot() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let source = tempfile::tempdir().unwrap();
    let archive = root.join("sample.tar");
    let mut spec = json!({
        "manifestVersion":1, "id":"example.local-worker", "name":"Archive Worker",
        "api":"^1.9","execution":"worker","version":"1.0.0","main":"main.mjs",
        "capabilities":["network"]
    });
    fs::write(
        source.path().join("main.mjs"),
        "throw Error('must not run')",
    )
    .unwrap();
    pack(source.path(), &spec, &archive);
    let review = || {
        let mut draft = plugin_source(archive.to_str().unwrap()).unwrap();
        prepare_worker_review(root, &mut draft).unwrap();
        draft
    };
    assert!(install_plugin(root, review()).is_err());
    assert!(install_reviewed_worker(root, review(), WorkerConsent::default()).is_err());
    let consent = WorkerConsent {
        checked: [dolina_plugin_api::Capability::Network].into(),
        ..Default::default()
    };
    install_reviewed_worker(root, review(), consent).unwrap();
    let first = current(root);
    spec["version"] = json!("2.0.0");
    pack(source.path(), &spec, &archive);
    let mut untrusted = update_source(&first).unwrap();
    prepare_worker_review(root, &mut untrusted).unwrap();
    fs::write(untrusted.staged.path().join("main.mjs"), "changed").unwrap();
    assert!(install_reviewed_worker(root, untrusted, Default::default()).is_err());
    assert_eq!(current(root).dir, first.dir);
    let mut pending = update_source(&first).unwrap();
    prepare_worker_review(root, &mut pending).unwrap();
    install_reviewed_worker(root, pending, Default::default()).unwrap();
    let second = current(root);
    assert_eq!(second.version, "2.0.0");
    assert_eq!(
        second.worker.as_ref().unwrap().storage,
        first.worker.as_ref().unwrap().storage
    );
    uninstall_plugin(root, &second).unwrap();
    assert!(archive.is_file());
    assert!(Library::load(root).unwrap().plugins.is_empty());
}

#[test]
fn signed_worker_with_obsolete_sdk_can_upgrade_from_a_new_filename_but_cannot_run() {
    use crate::plugins::desktop;
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let install = |version: &str| {
        let archive = root.join(format!("download-{version}.dolina"));
        signed(
            json!({
                "manifestVersion":1, "id":"example.moved", "name":"Native Worker",
                "api":"^1.9","execution":"worker","version":version,
                "main":"main.mjs", "files": []
            }),
            &archive,
        );
        let mut draft = plugin_source(archive.to_str().unwrap())?;
        prepare_worker_review(root, &mut draft)?;
        install_reviewed_worker(
            root,
            draft,
            WorkerConsent {
                desktop: true,
                ..Default::default()
            },
        )
    };
    install("1.0.0").unwrap();
    Library::update(root, |library| {
        let old = &mut library.plugins[0];
        old.desktop = Some(desktop::sign_fixture_for(&old.dir, 0x34));
        old.worker.as_mut().unwrap().digest = worker::fingerprint(&old.dir)?;
        Ok(())
    })
    .unwrap();
    let old = current(root);
    assert!(desktop::verify_snapshot(&old).is_err());
    let mut wrong_id = old.clone();
    wrong_id.id = "another.publisher".into();
    assert!(desktop::verify_predecessor(&wrong_id).is_err());
    let mut wrong_receipt = old.clone();
    wrong_receipt.desktop = Some("0".repeat(64));
    assert!(desktop::verify_predecessor(&wrong_receipt).is_err());
    install("2.0.0").unwrap();
    let new = current(root);
    assert_eq!(new.version, "2.0.0");
    assert_eq!(
        new.worker.as_ref().unwrap().storage,
        old.worker.as_ref().unwrap().storage
    );
    desktop::verify_snapshot(&new).unwrap();
    assert!(rollback_source_at(root, &new).is_err());
    fs::write(new.dir.join("main.mjs"), "tampered").unwrap();
    assert!(install("3.0.0").is_err());
    assert_eq!(current(root).dir, new.dir);
}

#[test]
fn native_worker_upgrade_and_rollback_recheck_the_signature_and_request_new_consent() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let archive = root.join("desktop.dolina");
    let publish = |version| {
        signed(
            json!({
                "manifestVersion":1, "id":"example.desktop-worker", "name":"Native Worker",
                "api":"^1.9","execution":"worker","version":version,
                "main":"main.mjs", "files": []
            }),
            &archive,
        )
    };
    let review = |mut draft: PluginDraft, consent| {
        prepare_worker_review(root, &mut draft)?;
        install_reviewed_worker(
            root,
            draft,
            WorkerConsent {
                desktop: consent,
                ..Default::default()
            },
        )
    };
    let preview = || plugin_source(archive.to_str().unwrap()).unwrap();
    publish("1.0.0");
    assert!(review(preview(), false).is_err());
    review(preview(), true).unwrap();
    let first = current(root);
    assert!(first.desktop.is_some());
    publish("2.0.0");
    assert!(review(update_source(&first).unwrap(), false).is_err());
    assert_eq!(current(root).dir, first.dir);
    review(update_source(&first).unwrap(), true).unwrap();
    let second = current(root);
    assert_eq!(second.version, "2.0.0");
    assert_ne!(first.desktop, second.desktop);
    fs::remove_file(&archive).unwrap();
    assert!(review(rollback_source_at(root, &second).unwrap(), false).is_err());
    review(rollback_source_at(root, &second).unwrap(), true).unwrap();
    let restored = current(root);
    assert_eq!(restored.desktop, first.desktop);
    assert_eq!(
        restored.worker.as_ref().unwrap().storage,
        first.worker.as_ref().unwrap().storage
    );
    fs::write(second.dir.join("main.mjs"), "tampered").unwrap();
    assert!(rollback_source_at(root, &restored).is_err());
    assert_eq!(current(root).dir, restored.dir);
    uninstall_plugin(root, &restored).unwrap();
    assert!(Library::load(root).unwrap().plugin_previous.is_empty());
}

#[test]
fn native_service_requires_consent_and_rejects_swapped_or_unsigned_upgrades() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let archive = root.join("desktop.tar");
    let spec = json!({
        "manifestVersion":1, "id":"example.desktop-service", "name":"Native service",
        "api":"^1.6","execution":"declarative","version":"1.0.0","files":["main.mjs"],
        "contributes":{"mcpServers":{"fixture":{"command":"node","args":["${PLUGIN_ROOT}/main.mjs"]}}}
    });
    signed(spec.clone(), &archive);
    let preview = || plugin_source(archive.to_str().unwrap()).unwrap();
    assert!(preview().needs_service_review());
    assert!(install_plugin(root, preview()).is_err());
    install_reviewed_plugin(root, preview(), true).unwrap();
    let first = current(root);
    assert!(first.desktop.is_some());
    let swapped = preview();
    fs::write(swapped.staged.path().join("main.mjs"), "mutated").unwrap();
    assert!(install_reviewed_plugin(root, swapped, true).is_err());
    let plain = tempfile::tempdir().unwrap();
    fs::write(plain.path().join("main.mjs"), "unsigned").unwrap();
    pack(plain.path(), &spec, &archive);
    assert!(install_reviewed_plugin(root, preview(), true).is_err());
    assert_eq!(current(root).dir, first.dir);
}

#[test]
fn review_copy_keeps_staged_files_for_the_open_dialog() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let archive = root.join("desktop.tar");
    signed(json!({
        "manifestVersion":1, "id":"example.review-copy", "name":"Review copy",
        "api":"^1.6","execution":"declarative","version":"1.0.0","files":["main.mjs"],
        "contributes":{"mcpServers":{"fixture":{"command":"node","args":["${PLUGIN_ROOT}/main.mjs"]}}}
    }), &archive);
    let shown = plugin_source(archive.to_str().unwrap()).unwrap();
    assert!(install_reviewed_plugin(root, shown.clone(), false).is_err());
    assert!(shown.staged.path().join("main.mjs").is_file());
    install_reviewed_plugin(root, shown.clone(), true).unwrap();
    assert!(shown.staged.path().join("main.mjs").is_file());
    assert_eq!(shown.plugin.name, "Review copy");
    assert!(current(root).desktop.is_some());
}

#[test]
fn desktop_market_requires_bound_receipts_consent_and_monotonic_updates() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let repo = tempfile::tempdir().unwrap();
    let dir = repo.path();
    let archive = dir.join("native.dolina");
    fs::create_dir(dir.join(".git")).unwrap();
    fs::write(dir.join(".git/HEAD"), "ab".repeat(20)).unwrap();
    fs::create_dir(dir.join(".dolina-plugin")).unwrap();
    let index = dir.join(".dolina-plugin/marketplace.json");
    let market = Market { name: "test".into(), url: "https://example.invalid/catalog.git".into() };
    for worker in [false, true] {
        let item = |version: &str| {
            let mut spec = json!({
                "manifestVersion":1, "id":"example.signed", "name":"Verified",
                "api":"^1.9","execution":"worker","version":version,
                "main":"main.mjs", "files":[]
            });
            if !worker {
                spec["execution"] = json!("declarative");
                spec["api"] = json!("^1.6");
                spec.as_object_mut().unwrap().remove("main");
                spec["files"] = json!(["main.mjs"]);
                spec["contributes"] = json!({"mcpServers":{"sample":{"command":"node","args":["${PLUGIN_ROOT}/main.mjs"]}}});
            }
            signed(spec, &archive);
            let digest = read_plugin(&archive).unwrap().desktop.unwrap();
            json!({"name":"example.signed","version":version,
                   "source":{"source":"desktop","path":"native.dolina","desktop":digest}})
        };
        let inspect = |items: Value| {
            fs::write(&index, json!({"plugins":items}).to_string()).unwrap();
            read_market(&market, dir.into())?.inspect(0)
        };
        let install = |mut draft: PluginDraft, desktop| {
            if worker {
                prepare_worker_review(root, &mut draft)?;
                install_reviewed_worker(root, draft, WorkerConsent { desktop, ..Default::default() })
            } else {
                install_reviewed_plugin(root, draft, desktop)
            }
        };
        let first = item("1.0.0");
        for (field, value) in [("/name", "other"), ("/version", "9.0.0"),
                               ("/source/path", "../native.dolina"), ("/source/desktop", "bad")] {
            let mut bad = first.clone();
            *bad.pointer_mut(field).unwrap() = json!(value);
            assert!(inspect(json!([bad])).is_err());
        }
        assert!(inspect(json!([first,first])).is_err());
        assert!(install(inspect(json!([first])).unwrap(), false).is_err());
        assert!(Library::load(root).unwrap().plugins.is_empty());
        install(inspect(json!([first])).unwrap(), true).unwrap();
        assert!(current(root).on);
        let stale = inspect(json!([first])).unwrap();
        let second = item("2.0.0");
        install(inspect(json!([second])).unwrap(), true).unwrap();
        assert!(install(stale, true).is_err());
        let newest = current(root);
        assert_eq!(newest.version, "2.0.0");
        assert!(newest.on);
        assert!(matches!(newest.source, Some(PluginSource::Market { .. })));
        fs::write(&archive, b"broken").unwrap();
        assert!(inspect(json!([second])).is_err());
        install(rollback_source_at(root, &newest).unwrap(), true).unwrap();
        assert_eq!(current(root).version, "1.0.0");
        uninstall_plugin(root, &current(root)).unwrap();
    }
}

#[test]
#[ignore = "run script/test-desktop-market.py with temporary loopback HTTPS Git server"]
fn desktop_market_over_https() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let repo = PathBuf::from(std::env::var_os("DOLINA_MARKET_TEST_REPO").unwrap());
    let url = std::env::var("DOLINA_MARKET_TEST_URL").unwrap();
    assert!(url.starts_with("https://127.0.0.1:"));
    assert!(repo.join(".git/isolated-market-test").is_file());
    let market = new_market("Local QA", &url).unwrap();
    let archive = repo.join("extension.dolina");
    let index = repo.join(".dolina-plugin/marketplace.json");
    fs::create_dir(repo.join(".dolina-plugin")).unwrap();
    let release = |version: &str, damaged: bool| {
        signed(json!({
            "manifestVersion":1, "id":"example.network", "name":"Online sample",
            "api":"^1.6","execution":"declarative","version":version,
            "files":["main.mjs"],
            "contributes":{"mcpServers":{"sample":{"command":"node","args":["${PLUGIN_ROOT}/main.mjs"]}}}
        }), &archive);
        let digest = read_plugin(&archive).unwrap().desktop.unwrap();
        let item = json!({"name":"example.network","version":version,
            "source":{"source":"desktop","path":"extension.dolina","desktop":digest}});
        fs::write(&index, json!({"plugins":[item]}).to_string()).unwrap();
        if damaged {
            fs::write(&archive, b"interrupted download").unwrap();
        }
        git(&["add", "--", "extension.dolina", ".dolina-plugin/marketplace.json"], &repo).unwrap();
        git(&["-c", "user.name=QA", "-c", "user.email=qa@example.invalid", "commit", "-qm", version], &repo).unwrap();
    };
    release("1.0.0", false);
    let original = cached_market(root, &market, false).unwrap();
    install_reviewed_plugin(root, original.inspect(0).unwrap(), true).unwrap();
    let first = current(root);
    assert_eq!(first.version, "1.0.0");
    release("1.1.0", false);
    let upgrade = update_source_at(root, &first).unwrap();
    assert_eq!(upgrade.plugin.version, "1.1.0");
    assert_ne!(first.sha, upgrade.plugin.sha);
    assert_eq!(current(root).dir, first.dir);
    install_reviewed_plugin(root, upgrade, true).unwrap();
    let second = current(root);
    assert_eq!(second.version, "1.1.0");
    let cached = || {
        let entry = cached_market(root, &market, false).unwrap().inspect(0).unwrap();
        assert_eq!(entry.desktop, second.desktop);
        assert_eq!(entry.plugin.sha, second.sha);
    };
    release("1.2.0", true);
    assert!(update_source_at(root, &second).is_err());
    cached();
    release("1.0.0", false);
    assert!(update_source_at(root, &second).is_err());
    cached();
    fs::write(repo.join(".git/offline"), "").unwrap();
    assert!(update_source_at(root, &second).is_err());
    cached();
    assert_eq!(current(root).dir, second.dir);
    install_reviewed_plugin(root, rollback_source_at(root, &second).unwrap(), true).unwrap();
    assert_eq!(current(root).desktop, first.desktop);
    uninstall_plugin(root, &current(root)).unwrap();

    // A third-party declarative market needs neither a GitHub Release nor
    // a Dolina publisher key. It must stay bound to the author's HTTPS origin.
    fs::remove_file(repo.join(".git/offline")).unwrap();
    let folder = repo.join("plugins/notes");
    fs::create_dir_all(&folder).unwrap();
    let publish_notes = |version: &str| {
        fs::write(folder.join(FILE), json!({
            "manifestVersion":1, "id":"example.notes", "name":"Notes",
            "api":"^1.6","execution":"declarative","version":version,"files":["main.mjs"],
            "contributes":{"mcpServers":{"notes":{"command":"node","args":["${PLUGIN_ROOT}/main.mjs"]}}}
        }).to_string()).unwrap();
        fs::write(folder.join("main.mjs"),"throw Error('must not run')").unwrap();
        fs::write(&index,json!({"plugins":[{"name":"example.notes","version":version,
            "source":"./plugins/notes"}]}).to_string()).unwrap();
        git(&["add","--","plugins/notes",".dolina-plugin/marketplace.json"],&repo).unwrap();
        git(&["-c","user.name=QA","-c","user.email=qa@example.invalid","commit","-qm",version],&repo).unwrap();
    };
    publish_notes("1.0.0");
    let catalog=cached_market(root,&market,true).unwrap();
    install_reviewed_plugin(root,catalog.inspect(0).unwrap(),false).unwrap();
    let first=current(root);
    assert!(first.desktop.is_none());
    assert!(catalog.installed_from(&first,&catalog.items[0]));
    publish_notes("1.1.0");
    let update=update_source_at(root,&first).unwrap();
    assert_eq!(update.plugin.version,"1.1.0");
    install_reviewed_plugin(root,update,false).unwrap();
    let second=current(root);
    assert!(matches!(&second.source,Some(PluginSource::Market{market, ..}) if market.url==url));
    assert_ne!(second.sha,first.sha);
    install_reviewed_plugin(root,rollback_source_at(root,&second).unwrap(),false).unwrap();
    assert_eq!(current(root).version,"1.0.0");
    uninstall_plugin(root, &current(root)).unwrap();
}
