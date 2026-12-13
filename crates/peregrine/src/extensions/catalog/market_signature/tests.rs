use super::*;
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{Value, json};

pub(crate) fn key() -> Ed25519KeyPair {
    let rng = SystemRandom::new();
    let encoded = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    Ed25519KeyPair::from_pkcs8(encoded.as_ref()).unwrap()
}

pub(crate) fn public(key: &Ed25519KeyPair) -> [u8; 32] {
    key.public_key().as_ref().try_into().unwrap()
}

pub(crate) fn key_id(key: &Ed25519KeyPair) -> String {
    hash(&public(key))
}

pub(crate) fn payload_hash(payload: &Value) -> String {
    hash(&serde_json::to_vec(payload).unwrap())
}

pub(crate) fn sign(key: &Ed25519KeyPair, domain: &str, payload: &Value) -> Vec<u8> {
    sign_raw(key, domain, &serde_json::to_vec(payload).unwrap())
}

fn sign_raw(key: &Ed25519KeyPair, domain: &str, bytes: &[u8]) -> Vec<u8> {
    let mut message = domain.as_bytes().to_vec();
    message.push(0);
    message.extend_from_slice(bytes);
    serde_json::to_vec(&json!({
        "keyId":key_id(key),
        "payload":STANDARD.encode(bytes),
        "signature":STANDARD.encode(key.sign(&message).as_ref()),
    }))
    .unwrap()
}

const MARKET: &str = "https://example.invalid/team/market.git";
const ID: &str = "example.team-workflow";
const NOW: u64 = 1_797_033_600;
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

struct Fixture {
    dir: tempfile::TempDir,
    author: Ed25519KeyPair,
    reviewer: Ed25519KeyPair,
    authors: [Author<'static>; 1],
    release: Value,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let example =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/team-workflow");
        for name in [manifest::FILE, "main.mjs", "sdk.mjs"] {
            fs::copy(example.join(name), dir.path().join(name)).unwrap();
        }
        let digest = package_digest(dir.path()).unwrap();
        let author = key();
        let authors = [Author {
            id: ID,
            name: "本地作者",
            key: public(&author),
        }];
        let release = json!({
            "market":MARKET, "entry":"team-workflow", "source":"./plugins/team-workflow",
            "id":ID,"version":"0.1.0","api":"^1.7","digest":digest,
            "capabilities":["automation:read","changes:read","storage:own"]
        });
        Self {
            dir,
            author,
            reviewer: key(),
            authors,
            release,
        }
    }
    fn trust(&self) -> Trust<'_> {
        Trust {
            market: MARKET,
            name: "团队市场",
            reviewer: public(&self.reviewer),
            authors: &self.authors,
        }
    }
    fn entry<'a>(&'a self, bytes: &'a [u8]) -> Entry<'a> {
        Entry {
            market: MARKET,
            name: "team-workflow",
            source: "./plugins/team-workflow",
            version: "0.1.0",
            commit: COMMIT,
            release: bytes,
            dir: self.dir.path(),
        }
    }
    fn snapshot(&self, seq: u64, status: &str) -> Value {
        json!({
            "market":MARKET, "sequence":seq, "issuedAt":NOW,"expiresAt":NOW+LIFETIME,
            "releases":[{"id":ID,"version":"0.1.0","authorKeyId":key_id(&self.author),
                "releaseHash":payload_hash(&self.release),"status":status}]
        })
    }
    fn refresh(&self, snapshot: &Value, w: &mut Watermark) -> Result<()> {
        refresh(
            &self.trust(),
            &sign(&self.reviewer, REVIEWS, snapshot),
            NOW,
            w,
        )
    }
    fn approved(&self) -> Watermark {
        let mut w = Watermark::default();
        self.refresh(&self.snapshot(42, "approved"), &mut w)
            .unwrap();
        w
    }
    fn verify(&self, w: &Watermark) -> Result<Verified> {
        verify(
            &self.trust(),
            self.entry(&sign(&self.author, RELEASE, &self.release)),
            NOW,
            w,
        )
    }
}

#[test]
fn released_team_workflow_matches_rust_pack_and_snapshot_fingerprint() {
    let f = Fixture::new();
    let w = f.approved();
    let proof = f.verify(&w).unwrap();
    let output = tempfile::tempdir().unwrap();
    let actual = worker::dev(
        [
            "pack".into(),
            f.dir.path().as_os_str().to_owned(),
            output.path().join("dev.tar").into_os_string(),
        ]
        .into_iter(),
    )
    .unwrap();
    assert_eq!(actual["digest"], proof.digest());
    assert_eq!(
        proof.fingerprint(),
        worker::fingerprint(f.dir.path()).unwrap()
    );
    assert_ne!(proof.digest(), proof.fingerprint());
    assert_eq!(proof.author(), "本地作者");
    assert_eq!(proof.author_key_id(), key_id(&f.author));
    assert_eq!(proof.entry(), "team-workflow");
    assert_eq!(proof.source(), "./plugins/team-workflow");
    assert_eq!(proof.commit(), COMMIT);
    assert_eq!(proof.market(), MARKET);
    assert_eq!(proof.sequence(), 42);
    assert_eq!(proof.envelope(), sign(&f.author, RELEASE, &f.release));
    assert_eq!(w.expires_at(), NOW + LIFETIME);
    assert!(w.approved(
        proof.id(),
        proof.version(),
        proof.author_key_id(),
        proof.release_hash()
    ));
    assert!(f.verify(&Watermark::default()).is_err());
}

#[test]
fn every_signed_file_and_only_declared_files_must_be_present() {
    let f = Fixture::new();
    let w = f.approved();
    for name in ["main.mjs", "sdk.mjs", manifest::FILE] {
        let path = f.dir.path().join(name);
        let before = fs::read(&path).unwrap();
        fs::write(&path, [before.as_slice(), b" "].concat()).unwrap();
        assert!(f.verify(&w).is_err(), "{name}");
        fs::remove_file(&path).unwrap();
        assert!(f.verify(&w).is_err());
        fs::write(&path, before).unwrap();
    }
    let extra = f.dir.path().join("extra");
    fs::write(&extra, b"unused").unwrap();
    assert!(package_digest(f.dir.path()).is_err());
    fs::remove_file(&extra).unwrap();
    fs::create_dir(&extra).unwrap();
    assert!(package_digest(f.dir.path()).is_err());
    fs::remove_dir(&extra).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("main.mjs", &extra).unwrap();
        assert!(package_digest(f.dir.path()).is_err());
        fs::remove_file(&extra).unwrap();
    }
    f.verify(&w).unwrap();
}

#[test]
fn digest_rejects_ambiguous_and_oversized_packages() {
    let f = Fixture::new();
    let m = f.dir.path().join(manifest::FILE);
    let original: Value = serde_json::from_slice(&fs::read(&m).unwrap()).unwrap();
    for files in [
        json!(["sdk.mjs", "sdk.mjs"]),
        json!(["sdk.mjs", "main.mjs"]),
        json!(["../sdk.mjs"]),
        json!(["sdk.mjs", "SDK.mjs"]),
    ] {
        let mut document = original.clone();
        document["files"] = files;
        fs::write(&m, document.to_string()).unwrap();
        assert!(package_digest(f.dir.path()).is_err());
    }
    let mut document = original.clone();
    document["api"] = json!("^1.9");
    fs::write(&m, document.to_string()).unwrap();
    assert!(package_digest(f.dir.path()).is_err());
    fs::write(&m, original.to_string()).unwrap();
    fs::File::create(f.dir.path().join("sdk.mjs"))
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    assert!(package_digest(f.dir.path()).is_err());
    fs::File::create(m)
        .unwrap()
        .set_len(256 * 1024 + 1)
        .unwrap();
    assert!(package_digest(f.dir.path()).is_err());
}

#[test]
fn exact_trust_entry_purpose_and_signature_are_required() {
    let f = Fixture::new();
    let w = f.approved();
    let signed = sign(&f.author, RELEASE, &f.release);
    let e = f.entry(&signed);
    for changed in [
        Entry { name: "other", ..e },
        Entry {
            market: "https://example.invalid/other",
            ..e
        },
        Entry {
            source: "./plugins/../plugins/team-workflow",
            ..e
        },
        Entry {
            source: "./plugins/other",
            ..e
        },
        Entry {
            version: "0.1.1",
            ..e
        },
        Entry {
            commit: "HEAD",
            ..e
        },
    ] {
        assert!(verify(&f.trust(), changed, NOW, &w).is_err());
    }
    for changed in [
        sign(&key(), RELEASE, &f.release),
        sign(&f.author, REVIEWS, &f.release),
        sign(&f.reviewer, RELEASE, &f.release),
        vec![b' '; RELEASE_MAX + 1],
    ] {
        assert!(verify(&f.trust(), f.entry(&changed), NOW, &w).is_err());
    }
    let mut same_id: Value = serde_json::from_slice(&signed).unwrap();
    same_id["signature"] = json!(STANDARD.encode([0; 64]));
    assert!(verify(&f.trust(), f.entry(same_id.to_string().as_bytes()), NOW, &w).is_err());
    let t = f.trust();
    let wrong_id = [Author {
        id: "example.other",
        ..f.authors[0]
    }];
    let duplicates = [f.authors[0]; 2];
    for trust in [
        Trust { authors: &[], ..t },
        Trust {
            authors: &duplicates,
            ..t
        },
        Trust {
            authors: &wrong_id,
            ..t
        },
        Trust {
            market: "http://example.invalid/team/market.git",
            ..t
        },
        Trust {
            market: "https://a:b@example.invalid/team/market.git",
            ..t
        },
        Trust {
            reviewer: public(&f.author),
            ..t
        },
        Trust {
            reviewer: public(&key()),
            ..t
        },
    ] {
        assert!(verify(&trust, e, NOW, &w).is_err());
    }
    let s = f.snapshot(44, "approved");
    for changed in [
        sign(&key(), REVIEWS, &s),
        sign(&f.reviewer, RELEASE, &s),
        sign(&f.author, REVIEWS, &s),
        vec![b' '; REVIEWS_MAX + 1],
    ] {
        assert!(refresh(&t, &changed, NOW, &mut w.clone()).is_err());
    }
}

#[test]
fn even_two_legitimate_signatures_cannot_change_package_identity_or_permissions() {
    let mut f = Fixture::new();
    let initial = f.release.clone();
    for (field, value) in [
        ("market", json!("https://example.invalid/other")),
        ("source", json!("./other")),
        ("entry", json!("other")),
        ("api", json!("^1.9")),
        ("id", json!("example.other")),
        ("version", json!("0.1.1")),
        ("digest", json!("0".repeat(64))),
        ("capabilities", json!(["network"])),
        (
            "capabilities",
            json!([
                "automation:read",
                "automation:read",
                "changes:read",
                "storage:own"
            ]),
        ),
        (
            "capabilities",
            json!(["changes:read", "automation:read", "storage:own"]),
        ),
        ("other", json!(true)),
    ] {
        f.release = initial.clone();
        f.release[field] = value;
        assert!(f.verify(&f.approved()).is_err(), "{field}");
    }
}

#[test]
fn exact_raw_payload_bytes_are_signed_and_reviewed() {
    let f = Fixture::new();
    let padded = serde_json::to_vec_pretty(&f.release).unwrap();
    let signed = sign_raw(&f.author, RELEASE, &padded);
    let mut w = f.approved();
    assert!(verify(&f.trust(), f.entry(&signed), NOW, &w).is_err());
    let mut review = f.snapshot(42, "approved");
    review["releases"][0]["releaseHash"] = json!(hash(&padded));
    w = Watermark::default();
    f.refresh(&review, &mut w).unwrap();
    verify(&f.trust(), f.entry(&signed), NOW, &w).unwrap();
    let mut changed: Value = serde_json::from_slice(&signed).unwrap();
    changed["payload"] = json!(STANDARD.encode(f.release.to_string()));
    assert!(verify(&f.trust(), f.entry(changed.to_string().as_bytes()), NOW, &w).is_err());
}

#[test]
fn expiry_is_exclusive_and_invalid_refresh_does_not_poison_the_clock() {
    let f = Fixture::new();
    let mut w = f.approved();
    let old = serde_json::to_value(&w).unwrap();
    let release = sign(&f.author, RELEASE, &f.release);
    let snap = sign(&f.reviewer, REVIEWS, &f.snapshot(43, "approved"));
    verify(&f.trust(), f.entry(&release), NOW + LIFETIME - 1, &w).unwrap();
    for bad_now in [NOW - 1, NOW + LIFETIME, u64::MAX] {
        assert!(verify(&f.trust(), f.entry(&release), bad_now, &w).is_err());
        assert!(refresh(&f.trust(), &snap, bad_now, &mut w).is_err());
    }
    for (field, value) in [
        ("issuedAt", json!(NOW + 1)),
        ("expiresAt", json!(NOW)),
        ("expiresAt", json!(NOW + LIFETIME + 1)),
        ("expiresAt", json!(u64::MAX)),
        ("issuedAt", json!(-1)),
        ("sequence", json!(-1)),
        ("sequence", json!(0.1)),
        ("market", json!("https://example.invalid/other.git")),
        ("extra", json!(true)),
    ] {
        let mut s = f.snapshot(43, "approved");
        s[field] = value;
        assert!(f.refresh(&s, &mut w).is_err(), "{field}");
    }
    assert_eq!(serde_json::to_value(&w).unwrap(), old);
    f.verify(&w).unwrap();
}

#[test]
fn strict_signed_input_rejects_malformed_and_ambiguous_data() {
    let f = Fixture::new();
    let mut w = Watermark::default();
    let s = f.snapshot(42, "approved");
    let signed = sign(&f.reviewer, REVIEWS, &s);
    let envelope: Value = serde_json::from_slice(&signed).unwrap();
    let without_padding = envelope["signature"]
        .as_str()
        .unwrap()
        .trim_end_matches('=');
    for (field, value) in [
        ("keyId", json!(key_id(&f.reviewer).to_uppercase())),
        ("signature", json!(without_padding)),
        ("payload", json!("!")),
        ("extra", json!(false)),
    ] {
        let mut bad = envelope.clone();
        bad[field] = value;
        assert!(refresh(&f.trust(), bad.to_string().as_bytes(), NOW, &mut w).is_err());
    }
    let dup = format!(
        r#"{{"keyId":"{}",{}"#,
        key_id(&f.reviewer),
        &envelope.to_string()[1..]
    );
    assert!(refresh(&f.trust(), dup.as_bytes(), NOW, &mut w).is_err());
    let raw = s.to_string();
    let duplicate = format!(r#"{{"sequence":42,{}"#, &raw[1..]);
    let huge = raw.replace("\"sequence\":42", "\"sequence\":18446744073709551616");
    let duplicate_status = raw.replace("\"status\":", "\"status\":\"approved\",\"status\":");
    for invalid in [
        duplicate.as_bytes(),
        duplicate_status.as_bytes(),
        huge.as_bytes(),
        &[0xff, 0x01],
        b"[]",
    ] {
        assert!(
            refresh(
                &f.trust(),
                &sign_raw(&f.reviewer, REVIEWS, invalid),
                NOW,
                &mut w
            )
            .is_err()
        );
    }
    for (field, value) in [
        ("status", json!("ok")),
        ("releaseHash", json!("X".repeat(64))),
        ("authorKeyId", json!(key_id(&f.reviewer))),
        ("id", json!("not-namespaced")),
        ("version", json!("latest")),
        ("extra", json!(true)),
    ] {
        let mut bad = s.clone();
        bad["releases"][0][field] = value;
        assert!(f.refresh(&bad, &mut w).is_err(), "{field}");
    }
    let mut positional = s.clone();
    positional["releases"][0] = json!([
        ID,
        "0.1.0",
        key_id(&f.author),
        payload_hash(&f.release),
        "approved"
    ]);
    assert!(f.refresh(&positional, &mut w).is_err());
    let mut dup = s.clone();
    dup["releases"]
        .as_array_mut()
        .unwrap()
        .push(s["releases"][0].clone());
    assert!(f.refresh(&dup, &mut w).is_err());
    // A second, distinct version of the same identifier is valid history.
    dup["releases"][1]["version"] = json!("0.2.0");
    dup["releases"][1]["status"] = json!("pending");
    dup["releases"][1]["releaseHash"] = json!(hash(b"next"));
    f.refresh(&dup, &mut w).unwrap();
    f.verify(&w).unwrap();
}

#[test]
fn sequence_is_monotonic_across_absence_reload_and_same_version_replacement() {
    let f = Fixture::new();
    let mut w = f.approved();
    f.refresh(&f.snapshot(42, "approved"), &mut w).unwrap();
    for invalid in [f.snapshot(41, "approved"), f.snapshot(42, "pending")] {
        assert!(f.refresh(&invalid, &mut w).is_err());
    }
    let signed_pretty = sign_raw(
        &f.reviewer,
        REVIEWS,
        &serde_json::to_vec_pretty(&f.snapshot(42, "approved")).unwrap(),
    );
    assert!(refresh(&f.trust(), &signed_pretty, NOW, &mut w).is_err());
    let mut missing = f.snapshot(43, "approved");
    missing["releases"] = json!([]);
    f.refresh(&missing, &mut w).unwrap();
    let mut restored: Watermark =
        serde_json::from_value(serde_json::to_value(&w).unwrap()).unwrap();
    assert!(f.verify(&restored).is_err());
    assert!(
        f.refresh(&f.snapshot(42, "approved"), &mut restored)
            .is_err()
    );
    for field in ["authorKeyId", "releaseHash"] {
        let mut bad = f.snapshot(44, "approved");
        bad["releases"][0][field] = json!(hash(b"changed"));
        assert!(f.refresh(&bad, &mut restored).is_err());
    }
    assert_eq!(restored.sequence(), 43);
    f.refresh(&f.snapshot(44, "pending"), &mut restored)
        .unwrap();
    assert!(f.verify(&restored).is_err());
    f.refresh(&f.snapshot(45, "approved"), &mut restored)
        .unwrap();
    f.verify(&restored).unwrap();
}

#[test]
fn withdrawal_is_permanent_even_after_omission_restart_and_reapproval() {
    let f = Fixture::new();
    let mut w = f.approved();
    let proof = f.verify(&w).unwrap();
    let approved =
        |w: &Watermark| w.approved(ID, "0.1.0", proof.author_key_id(), proof.release_hash());
    f.refresh(&f.snapshot(43, "withdrawn"), &mut w).unwrap();
    assert!(!approved(&w));
    assert!(f.verify(&w).is_err());
    let mut s = f.snapshot(44, "approved");
    s["releases"] = json!([]);
    f.refresh(&s, &mut w).unwrap();
    let mut restored: Watermark = serde_json::from_slice(&serde_json::to_vec(&w).unwrap()).unwrap();
    f.refresh(&f.snapshot(45, "approved"), &mut restored)
        .unwrap();
    assert!(!approved(&restored));
    assert_eq!(restored.sequence(), 45);
    assert!(f.verify(&restored).is_err());
    let restored: Watermark =
        serde_json::from_value(serde_json::to_value(&restored).unwrap()).unwrap();
    assert!(f.verify(&restored).is_err());
}

#[test]
fn corrupt_history_and_reviewer_substitution_do_not_become_trusted() {
    let f = Fixture::new();
    let w = f.approved();
    let encoded = serde_json::to_value(&w).unwrap();
    for field in ["reviewer", "history", "envelope", "checksum"] {
        let mut corrupted = encoded.clone();
        corrupted[field] = match field {
            "history" => json!([]),
            "reviewer" => json!([1, 2, 3]),
            _ => json!("invalid"),
        };
        assert!(serde_json::from_value::<Watermark>(corrupted).is_err());
    }
    assert!(serde_json::from_value::<Watermark>(Value::Null).is_err());
    // Even with a matching local checksum a damaged signature must fail.
    let mut record: Stored = serde_json::from_value(encoded.clone()).unwrap();
    let mut envelope: Value = serde_json::from_str(&record.envelope).unwrap();
    envelope["signature"] = json!(STANDARD.encode([0; 64]));
    record.envelope = envelope.to_string();
    record.checksum = record.checksum().unwrap();
    assert!(serde_json::from_value::<Watermark>(serde_json::to_value(record).unwrap()).is_err());
    // A valid record from another authority cannot be rebound to this market.
    let other = Fixture::new();
    let mut restored: Watermark = serde_json::from_value(encoded).unwrap();
    assert!(other.verify(&restored).is_err());
    assert!(
        other
            .refresh(&other.snapshot(43, "approved"), &mut restored)
            .is_err()
    );
    f.verify(&restored).unwrap();
}

#[test]
fn author_and_reviewer_cannot_opt_extra_manifests_or_launchers_into_the_channel() {
    let mut f = Fixture::new();
    let root = f.dir.path().to_owned();
    let manifest = root.join(manifest::FILE);
    let original: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    for name in [
        "package.json",
        "other/peregrine-plugin.json",
        "plugin.json",
        "setup.sh",
        "start.cmd",
        "postinstall.js",
        "launch.mjs",
    ] {
        let extra = root.join(name);
        fs::create_dir_all(extra.parent().unwrap()).unwrap();
        fs::write(&extra, b"{}").unwrap();
        let mut m = original.clone();
        m["files"] = json!(["sdk.mjs", name]);
        fs::write(&manifest, m.to_string()).unwrap();
        // The general-purpose SDK can package it. Even a correct digest
        // backed by both signatures cannot widen the channel allowlist.
        let pack =
            worker::dev(["validate".into(), root.as_os_str().to_owned()].into_iter()).unwrap();
        f.release["digest"] = pack["digest"].clone();
        assert!(f.verify(&f.approved()).is_err(), "{name}");
        assert!(package_digest(&root).is_err(), "{name}");
        fs::remove_file(&extra).unwrap();
        if let Some(parent) = extra.parent()
            && parent != root
        {
            fs::remove_dir(parent).unwrap()
        }
    }
    // Also reject renaming the entrypoint rather than listing a helper.
    let mut m = original.clone();
    m["main"] = json!("launch.mjs");
    fs::rename(root.join("main.mjs"), root.join("launch.mjs")).unwrap();
    fs::write(&manifest, m.to_string()).unwrap();
    assert!(package_digest(&root).is_err());
    fs::rename(root.join("launch.mjs"), root.join("main.mjs")).unwrap();
    let mut minimal = original;
    minimal["files"] = json!([]);
    fs::write(&manifest, minimal.to_string()).unwrap();
    fs::remove_file(root.join("sdk.mjs")).unwrap();
    fs::write(root.join("main.mjs"), "export {};").unwrap();
    f.release["digest"] = json!(package_digest(&root).unwrap());
    f.verify(&f.approved()).unwrap();
}
