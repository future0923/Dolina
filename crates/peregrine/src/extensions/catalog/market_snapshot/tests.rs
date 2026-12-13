use super::super::market_signature::{self as signature, tests as keys};
use super::*;
use serde_json::{Value, json};

const NAME: &str = "team-workflow";
const FOLDER: &str = "plugins/team-workflow";
const RELEASE: &str = ".peregrine-plugin/releases/team.json";

struct Market(TempDir);

impl Market {
    fn git(&self, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.0.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(self.0.path())
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn write(&self, path: &str, data: impl AsRef<[u8]>) {
        let path = self.0.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn listing() -> Value {
        json!({"name":NAME,"description":"团队流程","author":{"name":"untrusted"},
               "version":"0.1.0","source":format!("./{FOLDER}"),"workerRelease":"releases/team.json"})
    }

    fn new() -> Self {
        let repo = Self(tempfile::tempdir().unwrap());
        repo.git(&["init", "--object-format=sha1", "-q"]);
        repo.write(INDEX, json!({"name":"team","plugins":[Self::listing(),{"name":"other","source":{"type":"url"}}]}).to_string());
        repo.write(REVIEWS, b"review-bytes");
        repo.write(RELEASE, b"release-bytes");
        for name in [manifest::FILE, "main.mjs", "sdk.mjs"] {
            let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../examples/plugins/team-workflow")
                .join(name);
            repo.write(&format!("{FOLDER}/{name}"), fs::read(source).unwrap());
        }
        repo
    }

    fn commit(&self) -> String {
        self.git(&["add", "-A"]);
        self.commit_index()
    }

    fn commit_index(&self) -> String {
        self.git(&["commit", "-qm", "isolated snapshot", "--allow-empty"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot::open(self.0.path(), &self.commit()).unwrap()
    }
}

#[test]
fn author_and_reviewer_signatures_are_verified_on_the_requested_git_bytes() {
    let repo = Market::new();
    let author = keys::key();
    let reviewer = keys::key();
    let trust = signature::Trust {
        name: "Fixture",
        market: "https://example.invalid/team/market.git",
        reviewer: keys::public(&reviewer),
        authors: &[signature::Author {
            id: "example.team-workflow",
            name: "Author",
            key: keys::public(&author),
        }],
    };
    let digest = signature::package_digest(&repo.0.path().join(FOLDER)).unwrap();
    let release = json!({
        "market":trust.market,"entry":NAME,"source":format!("./{FOLDER}"),"id":"example.team-workflow",
        "version":"0.1.0","api":"^1.7","digest":digest,
        "capabilities":["automation:read","changes:read","storage:own"]
    });
    let reviews = json!({"market":trust.market,"sequence":1,"issuedAt":100,"expiresAt":200,
        "releases":[{"id":"example.team-workflow","version":"0.1.0","authorKeyId":keys::key_id(&author),
        "releaseHash":keys::payload_hash(&release),"status":"approved"}]});
    repo.write(
        RELEASE,
        keys::sign(&author, "peregrine.release.v1", &release),
    );
    let signed = keys::sign(&reviewer, "peregrine.reviews.v1", &reviews);
    repo.write(REVIEWS, &signed);
    let first = repo.commit();
    repo.write(
        &format!("{FOLDER}/main.mjs"),
        b"throw Error('must never execute');",
    );
    let second = repo.commit();
    repo.git(&["replace", &first, &second]);
    repo.git(&["repack", "-ad"]);
    repo.write(INDEX, "modified working copy");
    repo.write(REVIEWS, b"changed after commit");
    repo.write(".gitattributes", "* filter=untrusted\n");
    repo.git(&["config", "filter.untrusted.smudge", "touch SHOULD_NOT_RUN"]);
    let check = |commit: &str| -> Result<_> {
        let snapshot = Snapshot::open(repo.0.path(), commit)?;
        assert_eq!(snapshot.reviews()?, signed);
        let mut watermark = signature::Watermark::default();
        signature::refresh(&trust, &snapshot.reviews()?, 150, &mut watermark)?;
        let pkg = snapshot.entry(NAME)?;
        signature::verify(
            &trust,
            signature::Entry {
                market: trust.market,
                name: &pkg.name,
                version: &pkg.version,
                source: &pkg.source,
                release: &pkg.release,
                dir: pkg.dir.path(),
                commit,
            },
            150,
            &watermark,
        )
    };
    assert_eq!(check(&first).unwrap().digest(), digest);
    assert!(check(&second).is_err());
    assert!(!repo.0.path().join("SHOULD_NOT_RUN").exists());
}

#[test]
fn only_full_commit_ids_in_the_exact_repository_are_accepted() {
    let repo = Market::new();
    let oid = repo.commit();
    for reference in [
        "HEAD",
        "",
        &oid[..12],
        &format!("{oid}^{{commit}}"),
        &"0".repeat(40),
        &repo.git(&["rev-parse", "HEAD^{tree}"]),
        &repo.git(&["rev-parse", &format!("HEAD:{INDEX}")]),
    ] {
        assert!(
            Snapshot::open(repo.0.path(), reference).is_err(),
            "{reference}"
        );
    }
    assert!(Snapshot::open(&repo.0.path().join(FOLDER), &oid).is_err());
    assert!(
        Snapshot::open(&repo.0.path().join(".git"), &oid)
            .unwrap()
            .entry(NAME)
            .is_ok()
    );
    repo.write(".git/objects/info/alternates", "../other\n");
    assert!(Snapshot::open(repo.0.path(), &oid).is_err());
}

#[test]
fn changing_a_loose_object_after_open_cannot_change_the_snapshot() {
    let repo = Market::new();
    let snapshot = repo.snapshot();
    let object = |name: &str| {
        let id = repo.git(&["rev-parse", &format!("HEAD:{FOLDER}/{name}")]);
        repo.0
            .path()
            .join(".git/objects")
            .join(&id[..2])
            .join(&id[2..])
    };
    let staged = repo.0.path().join(".git/replacement");
    fs::copy(object("sdk.mjs"), &staged).unwrap();
    fs::rename(staged, object("main.mjs")).unwrap();
    assert!(snapshot.entry(NAME).is_err());
}

#[test]
fn native_market_target_must_be_unique_signed_and_local() {
    let repo = Market::new();
    let item = Market::listing();
    for invalid in [
        json!({"plugins":[item,item]}),
        json!({"plugins":[{"name":"TEAM-WORKFLOW"},item]}),
        json!({"plugins":[{"name":NAME,"source":FOLDER,"version":"0.1.0"}]}),
        json!({"plugins":[[NAME,FOLDER,"0.1.0","releases/team.json"]]}),
    ] {
        repo.write(INDEX, invalid.to_string());
        assert!(repo.snapshot().entry(NAME).is_err());
    }
    repo.write(INDEX, format!(r#"{{"plugins":[],"plugins":[{item}]}}"#));
    assert!(repo.snapshot().entry(NAME).is_err());
    for (field, value) in [
        ("source", json!(format!("{FOLDER}/../team-workflow"))),
        ("source", json!("./plugins//team-workflow")),
        ("source", json!("plugins\\team-workflow")),
        ("source", json!({"type":"github","path":FOLDER})),
        ("workerRelease", json!("releases/./team.json")),
        ("workerRelease", json!("releases/../releases/team.json")),
        ("workerRelease", json!("reviews.json")),
        ("workerRelease", json!("/releases/team.json")),
        ("workerRelease", json!("missing.json")),
        ("version", json!("0.1.1")),
    ] {
        let mut entry = item.clone();
        entry[field] = value;
        repo.write(INDEX, json!({"plugins":[entry]}).to_string());
        assert!(repo.snapshot().entry(NAME).is_err(), "{entry}");
    }
}

#[test]
fn links_submodules_case_aliases_and_undeclared_files_cannot_be_staged() {
    let repo = Market::new();
    let first = repo.commit();
    let main = format!("{FOLDER}/main.mjs");
    let blob = repo.git(&["rev-parse", &format!("HEAD:{main}")]);
    for (mode, id, path) in [
        ("120000", &blob, INDEX),
        ("120000", &blob, REVIEWS),
        ("120000", &blob, RELEASE),
        ("120000", &blob, &main),
        ("160000", &first, &main),
        ("100644", &blob, &format!("{FOLDER}/README.md")),
        ("100644", &blob, ".peregrine-plugin/Reviews.json"),
        ("100644", &blob, "Plugins/shadow.txt"),
    ] {
        repo.git(&["read-tree", &first]);
        repo.git(&[
            "-c",
            "core.ignorecase=false",
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("{mode},{id},{path}"),
        ]);
        let snapshot = Snapshot::open(repo.0.path(), &repo.commit_index()).unwrap();
        assert!(snapshot.entry(NAME).is_err(), "{mode} {path}");
    }
    repo.git(&["read-tree", &first]);
    fs::remove_file(repo.0.path().join(REVIEWS)).unwrap();
    let missing = repo.snapshot();
    assert!(missing.reviews().is_err());
    assert!(missing.entry(NAME).is_err());
}

#[test]
fn binary_payloads_are_unmodified_and_all_declared_paths_must_exist() {
    let repo = Market::new();
    let file = format!("{FOLDER}/{}", manifest::FILE);
    let mut worker: Value =
        serde_json::from_slice(&fs::read(repo.0.path().join(&file)).unwrap()).unwrap();
    worker["files"] = json!(["sdk.mjs", "assets/订单.bin"]);
    repo.write(&file, worker.to_string());
    assert!(repo.snapshot().entry(NAME).is_err());
    let bytes = b"\xff\0\x01\r\n";
    repo.write(&format!("{FOLDER}/assets/订单.bin"), bytes);
    let package = repo.snapshot().entry(NAME).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            package.dir.path().metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert_eq!(
        &fs::read(package.dir.path().join("assets/订单.bin")).unwrap(),
        bytes
    );
    worker["files"] = json!(["sdk.mjs", "assets/订单.bin", "sdk.mjs"]);
    repo.write(&file, worker.to_string());
    assert!(repo.snapshot().entry(NAME).is_err());
}

#[test]
fn signature_manifest_and_blob_sizes_are_bounded_before_staging() {
    let repo = Market::new();
    for (path, limit) in [
        (RELEASE, 64 * 1024),
        (REVIEWS, MIB),
        (&format!("{FOLDER}/{}", manifest::FILE), 256 * 1024),
        (&format!("{FOLDER}/sdk.mjs"), 8 * MIB),
    ] {
        let previous = fs::read(repo.0.path().join(path)).unwrap();
        File::create(repo.0.path().join(path))
            .unwrap()
            .set_len((limit + 1) as u64)
            .unwrap();
        assert!(
            matches!(repo.snapshot().entry(NAME),Err(e) if e == TOO_LARGE),
            "{path}"
        );
        repo.write(path, previous);
    }
    let file = format!("{FOLDER}/{}", manifest::FILE);
    let mut worker: Value =
        serde_json::from_slice(&fs::read(repo.0.path().join(&file)).unwrap()).unwrap();
    worker["files"] = json!(["sdk.mjs", "a", "b", "c", "d"]);
    repo.write(&file, worker.to_string());
    for extra in ["a", "b", "c", "d"] {
        File::create(repo.0.path().join(FOLDER).join(extra))
            .unwrap()
            .set_len((8 * MIB) as u64)
            .unwrap();
    }
    assert!(matches!(repo.snapshot().entry(NAME),Err(e) if e == TOO_LARGE));
}
