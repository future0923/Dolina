use super::*;
use std::io::Cursor;

#[test]
fn pinned_releases_cover_supported_flavors_only() {
    let mut count = 0;
    for os in ["win", "linux", "darwin"] {
        for arch in ["arm64", "x64"] {
            let ext = if os == "win" { "zip" } else { "tar.gz" };
            let platform = format!("{os}-{arch}.{ext}");
            let mut releases = Vec::new();
            for (version, digest) in pins(Some(&platform)) {
                releases.push(version.major);
                assert_eq!(digest.len(), 64);
                assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
                count += 1;
            }
            assert_eq!(releases, vec![26, 24, 22]);
        }
    }
    assert_eq!(count, PINS.lines().count());
    assert_eq!(pins(None).count(), 0);
    assert_eq!(pins(Some("unknown.tar.gz")).count(), 0);
    for v in available() {
        assert!(fingerprint(&v).is_some());
    }
    assert!(fingerprint(&Version::new(24, 1, 9999)).is_none());
    assert!(install(&Version::new(24, 1, 9999), Path::new(".")).is_err());
}

#[test]
fn downloaded_bytes_must_match_pin_length_and_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let good = b"1234";
    let pin = format!("{:x}", Sha256::digest(good));
    let download = |src: &[u8], length| verified(src, length, &pin, tmp.path(), 4);
    assert!(download(b"abcd", Some(4)).is_err());
    assert!(download(b"12345", None).is_err());
    assert!(download(good, Some(5)).is_err());
    assert!(download(good, Some(3)).is_err());
    let mut bytes = Vec::new();
    download(good, None)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(&bytes, good);
}

#[test]
fn installation_never_follows_archive_paths_outside_npm_or_trusts_its_wrappers() {
    for bad in [
        "../n",
        "r/../x",
        "r/./x",
        "r//bin/node",
        "r/lib/node_modules/npm/../../n",
        "r/node_modules/npm/aux.txt",
        "r/bin/node:stream",
        "/r/LICENSE",
        "r/bin\\node",
        "rr/bin/node",
        "r/bin/node/",
        "r/bin/\0node",
        "r/lib/node_modules/npm/trailing.",
    ] {
        assert!(destination(bad.as_bytes(), "r", false).is_err(), "{bad}");
    }
    for ignored in [
        "r/lib/node_modules/corepack/a",
        "r/bin/npm",
        "r/node_modules/npm/.npmrc",
        "r/README.md",
        "r/bin/other",
    ] {
        assert_eq!(destination(ignored.as_bytes(), "r", false).unwrap(), None);
    }
    assert_eq!(
        destination(b"r/node.exe", "r", false).unwrap(),
        Some(PathBuf::from("bin/node.exe"))
    );
    assert_eq!(
        destination(b"r/node_modules/npm/bin/npm-cli.js", "r", false).unwrap(),
        Some(PathBuf::from("lib/node_modules/npm/bin/npm-cli.js"))
    );
}

fn tar_fixture(symlink: bool) -> Vec<u8> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    for file in [
        "r/LICENSE",
        "r/bin/node",
        "r/lib/node_modules/npm/bin/npm-cli.js",
        "r/lib/node_modules/other/index.js",
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o644);
        if file == "r/bin/node" && symlink {
            h.set_size(0);
            h.set_entry_type(tar::EntryType::Symlink);
            tar.append_link(&mut h, file, "../../outside").unwrap();
        } else {
            h.set_size(4);
            h.set_cksum();
            tar.append_data(&mut h, file, b"stub".as_slice()).unwrap();
        }
    }
    tar.into_inner().unwrap().finish().unwrap()
}

#[test]
fn gzip_requires_valid_trailer_and_regular_files_and_never_overwrites() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = tar_fixture(false);
    let root = tmp.path();
    untar(bytes.as_slice(), "r", root).unwrap();
    assert_eq!(fs::read(root.join("bin/node")).unwrap(), b"stub");
    assert!(!root.join("lib/node_modules/other").exists());
    assert!(untar(bytes.as_slice(), "r", root).is_err());
    assert!(untar(&bytes[..bytes.len() - 1], "r", &root.join("truncated")).is_err());
    assert!(untar(tar_fixture(true).as_slice(), "r", &root.join("linked")).is_err());
    assert!(!root.join("linked/bin/node").exists());
    assert!(write_entry(&root.join("huge"), io::empty(), MAX_EXPANDED + 1).is_err());
    assert!(write_entry(&root.join("too-short"), io::empty(), 2).is_err());
}

#[test]
fn zip_uses_same_layout_and_rejects_links() {
    use zip::write::SimpleFileOptions;
    let tmp = tempfile::tempdir().unwrap();
    let options = SimpleFileOptions::default();
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for name in [
        "r/node.exe",
        "r/LICENSE",
        "r/npm.cmd",
        "r/node_modules/npm/package.json",
    ] {
        archive.start_file(name, options).unwrap();
        archive.write_all(b"file").unwrap();
    }
    let data = archive.finish().unwrap().into_inner();
    unzip(Cursor::new(data), "r", tmp.path()).unwrap();
    assert_eq!(fs::read(tmp.path().join("bin/node.exe")).unwrap(), b"file");
    assert!(
        tmp.path()
            .join("lib/node_modules/npm/package.json")
            .is_file()
    );
    assert!(!tmp.path().join("npm.cmd").exists());
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    archive
        .add_symlink("r/node_modules/npm/file", "../../outside", options)
        .unwrap();
    let data = archive.finish().unwrap().into_inner();
    assert!(unzip(Cursor::new(data), "r", tmp.path()).is_err());
}

#[test]
#[ignore = "Downloads the pinned Node 24 distribution from nodejs.org to a temporary directory"]
fn official_node_24_installs_with_working_npm() {
    let tmp = tempfile::Builder::new()
        .prefix("Node QA ")
        .tempdir()
        .unwrap();
    let v = available().into_iter().find(|v| v.major == 24).unwrap();
    install(&v, tmp.path()).unwrap();
    assert!(
        tmp.path()
            .join("lib/node_modules/npm/bin/npm-cli.js")
            .is_file()
    );
    assert!(!tmp.path().join("lib/node_modules/npm/.npmrc").exists());
    #[cfg(unix)]
    {
        let npm = Command::new(tmp.path().join("bin/npm"))
            .current_dir(tmp.path())
            .env_clear()
            .env("HOME", tmp.path())
            .env("PATH", "/usr/bin:/bin")
            .arg("--version")
            .output()
            .unwrap();
        assert!(npm.status.success());
        assert!(Version::parse(String::from_utf8_lossy(&npm.stdout).trim()).is_ok());
    }
}

#[test]
fn interrupted_download_restarts_once_but_mismatched_digests_are_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let expected = format!("{:x}", Sha256::digest(b"1234"));
    for (slices, count, success) in [
        ([b"12".as_slice(), b"1234".as_slice()], 2, true),
        ([b"1".as_slice(), b"12".as_slice()], 2, false),
        ([b"ABCD".as_slice(), b"1234".as_slice()], 1, false),
    ] {
        let mut attempts = 0;
        let output = download(
            |remaining| {
                assert!(remaining <= Duration::from_secs(180));
                let input = slices[attempts];
                attempts += 1;
                verified(input, Some(4), &expected, temp.path(), 4)
            },
            Duration::ZERO,
        );
        assert_eq!(attempts, count);
        assert_eq!(output.is_ok(), success);
        if let Ok(mut file) = output {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"1234");
        }
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
