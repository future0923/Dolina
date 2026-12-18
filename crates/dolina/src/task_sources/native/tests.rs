use crate::plugins::worker;
use super::*;
use crate::extensions::{Library, catalog};
use dolina_plugin_api::Capability;

const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ADAPTER: Registration = Registration {
    plugin: "fixture.tasks",
    source: "inbox",
    fingerprints: &[HASH],
    revision: "login-v1",
    site_path: str::to_owned,
    login_paths: &["login"],
    create: || panic!("selection and invalidation must not start a client"),
};

#[test]
fn an_installed_layout_is_selected_with_its_own_matching_transport() {
    let old = (ADAPTER, "old");
    let current = (
        Registration {
            source: "current",
            ..ADAPTER
        },
        "new",
    );
    let layout = |items: &[(Registration, &'static str)], digest: &str| {
        select_entry(items, |pair| &pair.0, ADAPTER.plugin, "current", digest)
            .map(|entry| entry.map(|pair| pair.1))
    };
    assert_eq!(layout(&[old], HASH), Ok(None));
    assert_eq!(layout(&[old, current], HASH), Ok(Some("new")));
    assert_eq!(layout(&[current, current], HASH), Err(Error::Invalid));
    assert_eq!(layout(&[current], &"f".repeat(64)), Err(Error::Invalid));
}

#[test]
fn only_an_unregistered_key_can_fall_back_to_a_worker() {
    let adapters = [ADAPTER];
    assert!(
        select(&adapters, ADAPTER.plugin, ADAPTER.source, HASH)
            .unwrap()
            .is_some()
    );
    assert!(
        select(&adapters, "another", ADAPTER.source, HASH)
            .unwrap()
            .is_none()
    );
    assert!(
        select(&adapters, ADAPTER.plugin, "another", HASH)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        select(&[ADAPTER, ADAPTER], ADAPTER.plugin, ADAPTER.source, HASH),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        select(&adapters, ADAPTER.plugin, ADAPTER.source, &"0".repeat(64)),
        Err(Error::Invalid)
    ));
    for bad in [
        Registration {
            plugin: "../other",
            ..ADAPTER
        },
        Registration {
            source: "",
            ..ADAPTER
        },
        Registration {
            revision: "v1:v2",
            ..ADAPTER
        },
        Registration {
            fingerprints: &[],
            ..ADAPTER
        },
        Registration {
            fingerprints: &[HASH, "bad"],
            ..ADAPTER
        },
    ] {
        assert!(matches!(
            select(&[bad], bad.plugin, bad.source, HASH),
            Err(Error::Invalid)
        ));
    }
}

// Install a local sample in an isolated library. No Worker, credentials,
// network, model, or desktop window are needed to exercise the lease pool.
fn fixture() -> (tempfile::TempDir, Target, Config) {
    let root = tempfile::tempdir().unwrap();
    let package = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/plugins/incident-desk")
        .canonicalize()
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().canonicalize().unwrap();
    catalog::copy_tree(&package, &source).unwrap();
    let manifest = source.join("dolina-plugin.json");
    let mut contents: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    contents["capabilities"] = json!(["network"]);
    std::fs::write(manifest, contents.to_string()).unwrap();
    let mut draft = catalog::plugin_source(source.to_str().unwrap()).unwrap();
    catalog::prepare_worker_review(root.path(), &mut draft).unwrap();
    let consent = catalog::WorkerConsent {
        checked: [Capability::Network].into(),
        sidebar: ["incidents".into()].into(),
        ..Default::default()
    };
    catalog::install_reviewed_worker(root.path(), draft, consent).unwrap();
    let target = worker::pages::available(root.path(), Some(root.path())).remove(0);
    assert!(target.native_authorized(
        &Library::load(root.path()).unwrap(),
        &target.installation(root.path()).unwrap()
    ));
    let cfg = Config {
        account: "fixture".into(),
        url: "https://example.invalid/".into(),
        revision: agent_core::ConversationId::new_v4().to_string(),
        ..Default::default()
    };
    (root, target, cfg)
}

#[test]
fn missing_desktop_companion_revokes_the_worker_only_target() {
    let (root, target, _) = fixture();
    let root = root.path();
    let mut library = Library::load(root).unwrap();
    let installation = target.installation(root).unwrap();
    library.plugins[0].desktop = Some(HASH.to_owned());
    assert!(!target.native_authorized(&library, &installation));
    std::fs::write(
        root.join("library.json"),
        serde_json::to_vec(&library).unwrap(),
    )
    .unwrap();
    assert!(!target.active(root));
    assert!(worker::pages::available(root, Some(root)).is_empty());
}

#[test]
fn reauthorizing_the_same_snapshot_revokes_borrowers_and_the_old_worker_marker() {
    let (root, target, mut cfg) = fixture();
    let root = root.path();
    let route = |target: &Target, cfg: &Config| {
        request(
            root,
            target,
            "tasks.list",
            cfg,
            "",
            &Value::Null,
            false,
            None,
        )
    };
    assert!(route(&target, &cfg).is_err());
    cfg.adapter = Some(super::super::connection_marker(&target).unwrap());
    assert_eq!(route(&target, &cfg), Ok(None));
    let lease = acquire(root, &target, &cfg).unwrap();
    expire(&lease, Some(MAX_IDLE));
    let installed = || Library::load(root).unwrap().plugins.remove(0);
    catalog::set_worker_page(root, &installed(), &target.view, false).unwrap();
    assert!(lease.revoked.load(Ordering::Acquire));
    assert!(!cached(&lease));
    catalog::set_worker_page(root, &installed(), &target.view, true).unwrap();
    let new = worker::pages::available(root, Some(root)).remove(0);
    assert_eq!(new.fingerprint(), target.fingerprint());
    assert_ne!(new.view_epoch(), target.view_epoch());
    assert!(route(&new, &cfg).is_err());
}

#[test]
fn failed_login_and_expiry_keep_waiters_serialized_and_revocable() {
    let (root, target, cfg) = fixture();
    let borrow = || acquire(root.path(), &target, &cfg).unwrap();
    let first = borrow();
    let guard = first.client.lock().unwrap();
    let waiting = borrow();
    // First login fails while the second operation is waiting for the lock.
    expire(&first, None);
    let third = borrow();
    assert!(Arc::ptr_eq(&waiting, &third));
    assert!(third.client.try_lock().is_err());
    drop(guard);
    drop(first);

    let _guard = waiting.client.lock().unwrap();
    expire(&waiting, Some(MAX_IDLE));
    let weak = Arc::downgrade(&waiting);
    let deadline = || {
        POOL.lock()
            .unwrap()
            .iter()
            .find(|e| e.lease.ptr_eq(&weak))
            .unwrap()
            .cached
            .as_ref()
            .unwrap()
            .0
    };
    let first_expiry = deadline();
    release_cookie(&weak, first_expiry);
    assert!(!cached(&third));
    assert!(Arc::ptr_eq(&borrow(), &waiting));
    // Simulate a refreshed cookie with a shorter lifetime and a stale timer.
    expire(&waiting, Some(MAX_IDLE / 2));
    release_cookie(&weak, first_expiry);
    assert!(cached(&third));
    assert!(deadline() < first_expiry);
    release_cookie(&weak, deadline());
    end_connection(&cfg.revision);
    assert!(waiting.revoked.load(Ordering::Acquire));
    assert!(third.revoked.load(Ordering::Acquire));
}

#[test]
fn idle_expiry_drops_the_only_owner_and_dead_entries_do_not_take_capacity() {
    let (root, target, mut cfg) = fixture();
    let lease = acquire(root.path(), &target, &cfg).unwrap();
    expire(&lease, Some(MAX_IDLE));
    let weak = Arc::downgrade(&lease);
    let deadline = POOL
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.lease.ptr_eq(&weak))
        .unwrap()
        .cached
        .as_ref()
        .unwrap()
        .0;
    drop(lease);
    assert!(weak.upgrade().is_some());
    release_cookie(&weak, deadline);
    assert!(weak.upgrade().is_none());
    for _ in 0..20 {
        cfg.revision = agent_core::ConversationId::new_v4().to_string();
        let lease = acquire(root.path(), &target, &cfg).unwrap();
        expire(&lease, None);
        assert_eq!(Arc::strong_count(&lease), 1);
    }
}

#[test]
fn modified_snapshot_is_rejected_before_a_credential_can_be_used() {
    let (root, target, cfg) = fixture();
    assert_eq!(
        worker::fingerprint(&target.snapshot).unwrap(),
        target.fingerprint()
    );
    let invoke_list = || {
        invoke(
            root.path(),
            &target,
            &ADAPTER,
            &cfg,
            "",
            "tasks.list",
            &Value::Null,
            true,
            None,
        )
    };
    assert!(target.snapshot.starts_with(root.path()));
    std::fs::write(target.snapshot.join("main.mjs"), "changed").unwrap();
    assert_ne!(
        worker::fingerprint(&target.snapshot).unwrap(),
        target.fingerprint()
    );
    assert_eq!(invoke_list(), Err(Error::Revoked));
}
