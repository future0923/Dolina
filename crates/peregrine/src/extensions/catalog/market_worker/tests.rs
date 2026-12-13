use super::{
    channel::{Feed, Preview},
    signature::tests::{key, key_id, payload_hash, public, sign},
    *,
};
use crate::{
    extensions::{PluginScope, catalog},
    plugins::worker::{self, points},
};
use peregrine_plugin_api::Capability;
use ring::signature::Ed25519KeyPair;
use serde_json::{Value, json};
use std::{cell::RefCell, fs, path::PathBuf, process::Command};

const ID: &str = "example.team-workflow";
const NAME: &str = "team-workflow";
const URL: &str = "https://example.invalid/team/market.git";

#[derive(Clone)]
pub(super) struct Keys {
    pub id: String,
    pub reviewer: [u8; 32],
    pub author: [u8; 32],
}
thread_local! { static TEST_ROOT:RefCell<Option<(PathBuf,Keys)>>=const {RefCell::new(None)}; }

pub(super) fn keys(root: &Path, market: &str) -> Option<Keys> {
    TEST_ROOT.with_borrow(|value| {
        value
            .as_ref()
            .filter(|(path, _)| path == root && market == URL)
            .map(|(_, keys)| keys.clone())
    })
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;

    struct Fixture {
        feed: Feed,
        author: Ed25519KeyPair,
        reviewer: Ed25519KeyPair,
        releases: Vec<Value>,
        _temp: tempfile::TempDir,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            TEST_ROOT.set(None);
            worker::sync(&self.feed.profile, &Library::default());
        }
    }
    impl Fixture {
        fn git(&self, args: &[&str]) {
            let out = Command::new("git")
                .current_dir(&self.feed.repo)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "user.name=Local QA",
                    "-c",
                    "user.email=qa@example.invalid",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let feed = Feed {
                profile: base.join("profile"),
                repo: base.join("market"),
                url: URL.into(),
            };
            fs::create_dir(&feed.profile).unwrap();
            fs::create_dir_all(feed.repo.join(".peregrine-plugin")).unwrap();
            fs::create_dir_all(feed.repo.join("plugins/team-workflow")).unwrap();
            let author = key();
            let reviewer = key();
            TEST_ROOT.set(Some((
                feed.profile.clone(),
                Keys {
                    id: ID.into(),
                    author: public(&author),
                    reviewer: public(&reviewer),
                },
            )));
            let f = Self {
                feed,
                author,
                reviewer,
                releases: vec![],
                _temp: temp,
            };
            f.git(&["init", "-q"]);
            f
        }
        fn publish(&mut self, version: &str, seq: u64) {
            let package = self.feed.repo.join("plugins/team-workflow");
            let example =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/team-workflow");
            for file in ["main.mjs", "sdk.mjs"] {
                fs::copy(example.join(file), package.join(file)).unwrap();
            }
            let mut manifest: Value =
                serde_json::from_slice(&fs::read(example.join("peregrine-plugin.json")).unwrap())
                    .unwrap();
            manifest["version"] = json!(version);
            let mut capabilities = vec!["automation:read", "changes:read", "storage:own"];
            if version != "0.1.0" {
                capabilities.insert(2, "notifications");
            }
            manifest["capabilities"] = json!(capabilities);
            fs::write(package.join("peregrine-plugin.json"), manifest.to_string()).unwrap();
            let release = json!({"market":URL,"entry":NAME,"source":"./plugins/team-workflow","id":ID,
            "version":version,"api":"^1.7","digest":signature::package_digest(&package).unwrap(),"capabilities":capabilities});
            let dir = self.feed.repo.join(".peregrine-plugin");
            fs::write(
                dir.join("release.json"),
                sign(&self.author, "peregrine.release.v1", &release),
            )
            .unwrap();
            let listing = json!({"plugins":[{"name":NAME,"source":"./plugins/team-workflow","version":version,"workerRelease":"release.json"}]});
            fs::write(dir.join("marketplace.json"), listing.to_string()).unwrap();
            self.releases.push(
                json!({"id":ID,"version":version,"authorKeyId":key_id(&self.author),
           "releaseHash":payload_hash(&release),"status":"approved"}),
            );
            self.review(seq);
        }
        fn review(&self, seq: u64) {
            let payload = json!({"market":URL,"issuedAt":now()-2,"expiresAt":now()+3600,
            "sequence":seq,"releases":self.releases});
            fs::write(
                self.feed.repo.join(".peregrine-plugin/reviews.json"),
                sign(&self.reviewer, "peregrine.reviews.v1", &payload),
            )
            .unwrap();
            self.git(&["add", "-A"]);
            self.git(&["commit", "--allow-empty", "-qm", "test fixture"]);
        }
        fn state(&self) -> Library {
            Library::load(&self.feed.profile).unwrap()
        }
        fn install(&self, preview: Preview) -> Result<()> {
            let checked = preview
                .draft
                .worker_review
                .as_ref()
                .unwrap()
                .required
                .clone();
            self.feed.confirm(
                preview,
                catalog::WorkerConsent {
                    checked,
                    ..Default::default()
                },
            )
        }
        fn activate(&mut self) {
            self.publish("0.1.0", 1);
            let preview = self.feed.preview(NAME).unwrap();
            assert_eq!(preview.change.proof.author(), "测试作者");
            assert_eq!(preview.change.proof.digest().len(), 64);
            assert_eq!(
                preview.draft.worker_review.as_ref().unwrap().required.len(),
                3
            );
            self.install(preview).unwrap();
            assert!(self.state().plugins[0].on);
        }
        fn current(&self) -> Plugin {
            self.state().plugins.remove(0)
        }
    }

    fn offline(f: &Fixture, tamper: bool) -> Feed {
        let base = &f.feed.repo;
        let path = base.parent().unwrap().join("delivery.tar");
        let mut tar = tar::Builder::new(fs::File::create(&path).unwrap());
        let directory = base.join(".peregrine-plugin");
        let package = base.join("plugins/team-workflow");
        let catalog: Value =
            serde_json::from_slice(&fs::read(directory.join("marketplace.json")).unwrap()).unwrap();
        let mut listing = catalog["plugins"][0].clone();
        listing.as_object_mut().unwrap().remove("workerRelease");
        for (name, bytes) in [
            ("listing.json", serde_json::to_vec(&listing).unwrap()),
            (
                "release.json",
                fs::read(directory.join("release.json")).unwrap(),
            ),
            (
                "reviews.json",
                fs::read(directory.join("reviews.json")).unwrap(),
            ),
            (
                "package/peregrine-plugin.json",
                fs::read(package.join("peregrine-plugin.json")).unwrap(),
            ),
            (
                "package/main.mjs",
                if tamper {
                    b"throw 42".to_vec()
                } else {
                    fs::read(package.join("main.mjs")).unwrap()
                },
            ),
            (
                "package/sdk.mjs",
                fs::read(package.join("sdk.mjs")).unwrap(),
            ),
        ] {
            let mut header = tar::Header::new_ustar();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, bytes.as_slice())
                .unwrap();
        }
        tar.finish().unwrap();
        Feed {
            repo: path,
            profile: f.feed.profile.clone(),
            url: URL.into(),
        }
    }

    #[test]
    fn offline_and_market_share_proof_consent_and_permanent_withdrawal() {
        let mut f = Fixture::new();
        f.publish("0.1.0", 1);
        assert!(offline(&f, true).preview(NAME).is_err());
        let package = offline(&f, false);
        let preview = package.preview(NAME).unwrap();
        let consent = catalog::WorkerConsent {
            checked: preview
                .draft
                .worker_review
                .as_ref()
                .unwrap()
                .required
                .clone(),
            ..Default::default()
        };
        assert!(package.confirm(preview, Default::default()).is_err());
        package
            .confirm(package.preview(NAME).unwrap(), consent)
            .unwrap();
        let installed = f.current();
        assert!(installed.on);
        f.publish("0.2.0", 2);
        f.install(f.feed.preview(NAME).unwrap()).unwrap();
        assert_eq!(f.current().version, "0.2.0");
        assert!(package.preview(NAME).is_err());
        f.install(f.feed.rollback(ID).unwrap()).unwrap();
        assert_eq!(f.current().version, "0.1.0");
        f.releases[0]["status"] = json!("withdrawn");
        f.review(3);
        f.feed.refresh().unwrap();
        assert!(!f.current().on);
        catalog::uninstall_plugin(&f.feed.profile, &f.current()).unwrap();
        assert!(package.preview(NAME).is_err());
        assert!(f.state().plugins.is_empty());
    }

    #[test]
    fn staged_release_changes_abort_and_uninstall_does_not_reset_reviews() {
        let mut f = Fixture::new();
        f.publish("0.1.0", 1);
        let draft = f.feed.preview(NAME).unwrap();
        fs::write(draft.draft.plugin.dir.join("main.mjs"), "throw 9").unwrap();
        assert!(f.install(draft).is_err());
        assert!(f.state().plugins.is_empty());
        let first = f.feed.preview(NAME).unwrap();
        f.install(first).unwrap();
        let original = f.current();
        assert!(f.feed.preview(NAME).is_err());
        f.publish("0.2.0", 2);
        let update = f.feed.preview(NAME).unwrap();
        assert_eq!(
            update.draft.worker_review.as_ref().unwrap().required,
            [Capability::Notifications].into()
        );
        assert!(f.feed.confirm(update, Default::default()).is_err());
        let cancelled = f.feed.preview(NAME).unwrap();
        f.review(3);
        assert!(f.install(cancelled).is_err());
        let changed = f.feed.preview(NAME).unwrap();
        Library::update(&f.feed.profile, |s| {
            s.plugins[0].scope = PluginScope::Manual;
            Ok(())
        })
        .unwrap();
        assert!(f.install(changed).is_err());
        let missing = f.feed.preview(NAME).unwrap();
        let path = f.feed.repo.join(".git");
        fs::rename(&path, f.feed.repo.join("unavailable")).unwrap();
        assert!(f.install(missing).is_err());
        fs::rename(f.feed.repo.join("unavailable"), path).unwrap();
        assert_eq!(f.current().dir, original.dir);
        assert!(f.current().on);
        catalog::uninstall_plugin(&f.feed.profile, &original).unwrap();
        assert_eq!(watermark(&f.state(), URL).unwrap().sequence(), 3);
        f.review(2);
        assert!(f.feed.preview(NAME).is_err());
        f.review(4);
        f.install(f.feed.preview(NAME).unwrap()).unwrap();
        assert_ne!(
            f.current().worker.unwrap().storage,
            original.worker.unwrap().storage
        );
    }

    #[test]
    fn revoked_between_preview_and_confirm_blocks_install_and_existing_use() {
        let mut f = Fixture::new();
        f.activate();
        f.publish("0.2.0", 2);
        let update = f.feed.preview(NAME).unwrap();
        f.releases[1]["status"] = json!("withdrawn");
        f.review(3);
        assert!(f.install(update).is_err());
        assert!(f.current().on);
        f.releases[0]["status"] = json!("withdrawn");
        f.review(4);
        f.feed.refresh().unwrap();
        assert!(!f.current().on);
        Library::update(&f.feed.profile, |s| {
            s.plugins[0].on = true;
            Ok(())
        })
        .unwrap();
        assert!(!f.current().on);
        f.releases[0]["status"] = json!("approved");
        f.review(5);
        // A newer, valid snapshot advances the watermark even when it tries
        // to re-approve the withdrawn version. That version stays barred.
        f.feed.refresh().unwrap();
        let mark = watermark(&f.state(), URL).unwrap();
        assert_eq!(mark.sequence(), 5);
        assert!(!mark.approved(
            ID,
            "0.1.0",
            &key_id(&f.author),
            f.releases[0]["releaseHash"].as_str().unwrap()
        ));
        assert!(!f.current().on);
        catalog::uninstall_plugin(&f.feed.profile, &f.current()).unwrap();
    }

    #[test]
    fn failed_registry_write_and_explicit_disable_do_not_enable_a_release() {
        let mut f = Fixture::new();
        f.activate();
        let current = f.current();
        let root = &f.feed.profile;
        Library::update(root, |state| {
            state.plugins[0].on = false;
            Ok(())
        })
        .unwrap();
        f.publish("0.2.0", 2);
        let update = f.feed.preview(NAME).unwrap();
        let backup = f.feed.profile.join("library.json.bak");
        let saved = f.feed.profile.join("backup");
        fs::rename(&backup, &saved).unwrap();
        fs::create_dir(&backup).unwrap();
        assert!(f.install(update).is_err());
        assert_eq!(f.current().dir, current.dir);
        fs::remove_dir(&backup).unwrap();
        fs::rename(&saved, &backup).unwrap();
        f.install(f.feed.preview(NAME).unwrap()).unwrap();
        assert_eq!(f.current().version, "0.2.0");
        assert!(!f.current().on);
        f.releases[0]["status"] = json!("withdrawn");
        f.review(3);
        assert!(f.feed.rollback(ID).is_err());
        assert_eq!(f.current().version, "0.2.0");
    }

    #[test]
    fn damaged_persisted_approval_is_retained_but_never_used() {
        let mut f = Fixture::new();
        f.activate();
        let path = f.feed.profile.join("library.json");
        let mut state = f.state();
        let signed = state.clone();
        state.plugins[0].worker.as_mut().unwrap().market = None;
        fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(!f.current().on);
        state = signed;
        state
            .market_reviews
            .insert(URL.into(), json!({"corrupt":true}));
        fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(!f.current().on);
        assert!(f.feed.refresh().is_err());
        assert_eq!(f.state().market_reviews[URL]["corrupt"], true);
    }

    #[test]
    #[ignore = "Uses the local macOS Worker sandbox and Node. No model or remote service."]
    fn live_upgrade_and_rollback_preserve_data_but_not_old_grants() {
        let mut f = Fixture::new();
        f.activate();
        let root = f.feed.profile.clone();
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        let point = points::Point {
            plugin: ID.into(),
            id: "queue".into(),
        };
        let add =
            || points::send_handoff(&root, &project, &point, "交接", "本机回放").map(|v| v.message);
        let first = f.current();
        assert_eq!(worker::status(&root, &first), worker::Status::Idle);
        assert!(add().unwrap().contains("1 条"));
        f.publish("0.2.0", 2);
        f.install(f.feed.preview(NAME).unwrap()).unwrap();
        let second = f.current();
        assert_eq!(second.version, "0.2.0");
        assert_ne!(first.dir, second.dir);
        assert_eq!(worker::status(&root, &first), worker::Status::Idle);
        assert!(add().unwrap().contains("2 条"));
        let rollback = f.feed.rollback(ID).unwrap();
        assert_eq!(
            rollback
                .draft
                .worker_review
                .as_ref()
                .unwrap()
                .required
                .len(),
            3
        );
        assert!(f.feed.confirm(rollback, Default::default()).is_err());
        f.install(f.feed.rollback(ID).unwrap()).unwrap();
        let mut rolled = f.current();
        assert_eq!(rolled.version, "0.1.0");
        assert_ne!(rolled.dir, first.dir);
        assert_ne!(rolled.dir, second.dir);
        assert!(f.state().plugin_previous.is_empty());
        assert_eq!(
            rolled.worker.as_ref().unwrap().storage,
            first.worker.as_ref().unwrap().storage
        );
        rolled.scope = PluginScope::Manual;
        assert!(!rolled.active(&project, &[(ID.into(), first.dir)].into()));
        assert!(add().unwrap().contains("3 条"));
        f.releases[0]["status"] = json!("withdrawn");
        f.review(3);
        f.feed.refresh().unwrap();
        assert_eq!(worker::status(&root, &rolled), worker::Status::Idle);
        assert!(add().is_err());
    }
}
