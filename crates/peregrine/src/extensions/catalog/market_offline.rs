//! Inert, bounded transport for the same Worker admission flow as Git.
//! The archive hash identifies the exact bytes. Trust comes from the shared
//! release and review verifier, including its persisted withdrawal history.
use super::{
    Result, err,
    market_snapshot::{Package, private_dir, validate_path},
};
use crate::plugins::manifest;
use peregrine_plugin_api::{MAX_FRAME, WorkerManifest};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Cursor, Read as _, Write as _},
    ops::Range,
    path::Path,
};

const MAX_TAR: usize = 18 * 1024 * 1024;
const BLOCK: usize = 512;
const LISTING: &str = "listing.json";
const RELEASE: &str = "release.json";
const REVIEWS: &str = "reviews.json";
const MANIFEST: &str = "package/peregrine-plugin.json";
const MAIN: &str = "package/main.mjs";
const SDK: &str = "package/sdk.mjs";
const INVALID: &str = "离线包必须是完整的未压缩 tar，且只含指定的普通文件";
const LARGE: &str = "离线包或成员文件超出大小限制";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    name: String,
    source: String,
    version: String,
}

pub(super) struct Offline {
    // Never reopen a caller-controlled path between review and extraction.
    bytes: Vec<u8>,
    members: BTreeMap<String, Range<usize>>,
}

impl Offline {
    pub(super) fn open(path: &Path) -> Result<(String, Self)> {
        if !path.symlink_metadata().map_err(err)?.is_file() {
            return Err(INVALID.into());
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use rustix::fs::OFlags;
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW).bits() as i32);
        }
        let file = options.open(path).map_err(err)?;
        let meta = file.metadata().map_err(err)?;
        if !meta.is_file() || meta.len() > MAX_TAR as u64 {
            return Err(LARGE.into());
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take((MAX_TAR + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(err)?;
        if bytes.len() as u64 != meta.len() || !bytes.len().is_multiple_of(BLOCK) {
            return Err(INVALID.into());
        }
        let members = members(&bytes)?;
        Ok((
            format!("{:x}", Sha256::digest(&bytes)),
            Self { bytes, members },
        ))
    }

    fn get(&self, name: &str) -> Result<&[u8]> {
        let range = self.members.get(name).ok_or(INVALID)?;
        Ok(&self.bytes[range.clone()])
    }

    pub(super) fn reviews(&self) -> Result<Vec<u8>> {
        Ok(self.get(REVIEWS)?.to_vec())
    }

    pub(super) fn entry(self, name: &str) -> Result<Package> {
        // Decode the target after the caller has processed the signed reviews.
        // serde's positional struct encoding is not a native JSON listing.
        let listing = self.get(LISTING)?;
        let raw = self.get(MANIFEST)?;
        if [listing, raw]
            .iter()
            .any(|s| s.iter().find(|c| !c.is_ascii_whitespace()) != Some(&b'{'))
        {
            return Err(INVALID.into());
        }
        let item: Listing = serde_json::from_slice(listing).map_err(err)?;
        if item.name != name
            || name.trim().is_empty()
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            return Err("离线包条目无效或与所选插件不符".into());
        }
        validate_path(item.source.strip_prefix("./").unwrap_or(&item.source))?;
        semver::Version::parse(&item.version).map_err(err)?;
        let worker: WorkerManifest = serde_json::from_slice(raw).map_err(err)?;
        let sdk = self.members.contains_key(SDK);
        if worker.execution != "worker"
            || worker.manifest_version != 1
            || worker.api != "^1.7"
            || !manifest::namespace_id(&worker.id)
            || worker.version != item.version
            || worker.main != "main.mjs"
            || (sdk && worker.files != ["sdk.mjs"])
            || (!sdk && !worker.files.is_empty())
        {
            return Err("离线 Worker 清单、版本或声明文件与归档不符".into());
        }
        let dir = private_dir()?;
        // No tar paths, modes or timestamps are passed through to the filesystem.
        for (member, local) in [
            (MANIFEST, manifest::FILE),
            (MAIN, "main.mjs"),
            (SDK, "sdk.mjs"),
        ] {
            if member == SDK && !sdk {
                continue;
            }
            File::create_new(dir.path().join(local))
                .map_err(err)?
                .write_all(self.get(member)?)
                .map_err(err)?;
        }
        Ok(Package {
            name: item.name,
            source: item.source,
            version: item.version,
            release: self.get(RELEASE)?.to_vec(),
            dir,
        })
    }
}

fn members(bytes: &[u8]) -> Result<BTreeMap<String, Range<usize>>> {
    let mut tar = tar::Archive::new(Cursor::new(bytes));
    let mut files = BTreeMap::new();
    let mut next = 0;
    // Raw iteration exposes GNU long names, PAX overrides and sparse metadata
    // as members, rather than applying them to an otherwise valid filename.
    for entry in tar.entries_with_seek().map_err(err)?.raw(true) {
        let entry = entry.map_err(err)?;
        let header = entry.header();
        let old = header.as_old();
        let name = old.name.split(|b| *b == 0).next().ok_or(INVALID)?;
        let name = std::str::from_utf8(name).map_err(err)?;
        let limit = match name {
            LISTING | RELEASE => 64 * 1024,
            REVIEWS => 1024 * 1024,
            MANIFEST => 256 * 1024,
            MAIN | SDK => MAX_FRAME,
            _ => return Err(INVALID.into()),
        };
        if entry.size() == 0 {
            return Err(INVALID.into());
        }
        if entry.size() > limit as u64 {
            return Err(LARGE.into());
        }
        // These short, literal names require neither a ustar prefix nor GNU
        // continuation/sparse fields. Reject bytes hidden behind a NUL as well.
        let extension = if header.as_ustar().is_some() {
            345
        } else if header.as_gnu().is_some() {
            369
        } else {
            return Err(INVALID.into());
        };
        if !header.entry_type().is_file()
            || header.mode().map_err(err)? & !0o666 != 0
            || old.name[name.len()..]
                .iter()
                .chain(&old.linkname)
                .chain(&header.as_bytes()[extension..])
                .any(|b| *b != 0)
            || entry.raw_header_position() != next as u64
            || entry.raw_file_position() != (next + BLOCK) as u64
        {
            return Err(INVALID.into());
        }
        let start = next + BLOCK;
        let end = start + entry.size() as usize;
        next = end.next_multiple_of(BLOCK);
        if next > bytes.len()
            || bytes[end..next].iter().any(|b| *b != 0)
            || files.insert(name.to_owned(), start..end).is_some()
        {
            return Err(INVALID.into());
        }
    }
    // tar's normal iterator stops at the first zero block, including when a
    // second archive has been appended. Require a full, zero-only end marker.
    if bytes.len() < next + 2 * BLOCK
        || bytes[next..].iter().any(|b| *b != 0)
        || [LISTING, RELEASE, REVIEWS, MANIFEST, MAIN]
            .iter()
            .any(|name| !files.contains_key(*name))
    {
        return Err(INVALID.into());
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tar::{Builder, Header};

    const NAME: &str = "team-workflow";
    const CODE: &[u8] = b"throw Error('never execute')\r\n";

    fn contents(sdk: bool) -> Vec<(&'static str, Vec<u8>)> {
        let listing = json!({"name":NAME,"version":"0.1.0","source":"./plugins/team-workflow"});
        let manifest = json!({
            "manifestVersion":1,"id":"example.team-workflow","name":"Test",
            "api":"^1.7","execution":"worker","version":"0.1.0","main":"main.mjs",
            "files":if sdk {vec!["sdk.mjs"]} else {vec![]},
        });
        let mut parts = vec![
            (LISTING, listing.to_string().into_bytes()),
            (RELEASE, b"raw release".to_vec()),
            (REVIEWS, b"raw reviews".to_vec()),
            (MANIFEST, manifest.to_string().into_bytes()),
            (MAIN, CODE.to_vec()),
        ];
        if sdk {
            parts.push((SDK, b"export {};".to_vec()));
        }
        parts
    }

    fn archive(parts: Vec<(&str, Vec<u8>)>, change: impl Fn(&str, &mut Header)) -> Vec<u8> {
        let mut tar = Builder::new(Vec::new());
        for (name, body) in parts {
            let mut header = if name == MAIN {
                Header::new_gnu()
            } else {
                Header::new_ustar()
            };
            header.set_path(name).unwrap();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            change(name, &mut header);
            header.set_cksum();
            tar.append(&header, &body[..]).unwrap();
        }
        tar.into_inner().unwrap()
    }

    fn parse(bytes: &[u8]) -> Result<Offline> {
        let dir = private_dir()?;
        let path = dir.path().join("offline.tar");
        fs::write(&path, bytes).unwrap();
        let (hash, offline) = Offline::open(&path)?;
        assert_eq!(hash, format!("{:x}", Sha256::digest(bytes)));
        Ok(offline)
    }

    #[test]
    fn archive_is_pinned_and_only_worker_files_are_staged() {
        for sdk in [false, true] {
            let raw = archive(contents(sdk), |_, _| {});
            // The archive itself is gone before either method is called.
            let source = parse(&raw).unwrap();
            assert_eq!(source.reviews().unwrap(), b"raw reviews");
            let pkg = source.entry(NAME).unwrap();
            assert_eq!(pkg.release, b"raw release");
            assert_eq!(pkg.source, "./plugins/team-workflow");
            assert_eq!(pkg.version, "0.1.0");
            assert_eq!(fs::read(pkg.dir.path().join("main.mjs")).unwrap(), CODE);
            assert_eq!(pkg.dir.path().join("sdk.mjs").exists(), sdk);
            assert_eq!(
                fs::read_dir(pkg.dir.path()).unwrap().count(),
                2 + usize::from(sdk)
            );
            assert!(parse(&raw).unwrap().entry("different").is_err());
        }
    }

    #[test]
    fn reject_unlisted_duplicate_missing_and_noncanonical_paths() {
        for extra in [
            RELEASE,
            MAIN,
            "package/Main.mjs",
            "package/install.sh",
            "package/package.json",
            ".hidden",
            "nested/main.mjs",
        ] {
            let mut parts = contents(true);
            parts.push((extra, vec![0]));
            assert!(parse(&archive(parts, |_, _| {})).is_err(), "{extra}");
        }
        for i in 0..5 {
            let mut parts = contents(false);
            parts.remove(i);
            assert!(parse(&archive(parts, |_, _| {})).is_err());
        }
        for alias in [
            "package/../main.mjs",
            "./package/main.mjs",
            "/package/main.mjs",
            "package\\main.mjs",
            "package//main.mjs",
            "package/main.mjs\0hidden",
        ] {
            let raw = archive(contents(false), |name, header| {
                if name == MAIN {
                    let path = &mut header.as_old_mut().name;
                    path.fill(0);
                    path[..alias.len()].copy_from_slice(alias.as_bytes());
                }
            });
            assert!(parse(&raw).is_err(), "{alias}");
        }
    }

    #[test]
    fn reject_links_executable_modes_and_header_overrides() {
        for &kind in b"123456SxgLK" {
            let raw = archive(contents(true), |name, header| {
                if name == MAIN {
                    header.as_old_mut().linkflag = [kind];
                }
            });
            assert!(parse(&raw).is_err(), "{kind}");
        }
        for change in 0..4 {
            let raw = archive(contents(true), |name, header| match (change, name) {
                (0, MAIN) => header.set_mode(0o755),
                (1, MAIN) => header.set_link_name("hidden").unwrap(),
                (2, SDK) => header.as_ustar_mut().unwrap().prefix[0] = b'x',
                (3, MAIN) => header.as_gnu_mut().unwrap().isextended[0] = 1,
                _ => {}
            });
            assert!(parse(&raw).is_err(), "{change}");
        }
    }

    #[test]
    fn reject_bad_checksum_truncation_nonzero_padding_and_concatenation() {
        let raw = archive(contents(true), |_, _| {});
        for len in [
            raw.len() - 1,
            raw.len() - BLOCK,
            raw.len() - 2 * BLOCK,
            3 * BLOCK,
        ] {
            assert!(parse(&raw[..len]).is_err());
        }
        for index in [0, 2 * BLOCK - 1, raw.len() - 1] {
            let mut copy = raw.clone();
            copy[index] ^= 1;
            assert!(parse(&copy).is_err());
        }
        assert!(parse(&[raw.as_slice(), raw.as_slice()].concat()).is_err());
    }

    #[test]
    fn strict_listing_and_manifest_coverage_are_required() {
        for bad in [
            r#"{"name":"team-workflow","name":"team-workflow","version":"0.1.0","source":"./plugins/team-workflow"}"#,
            r#"{"name":"team-workflow","version":"0.1.0","source":"./plugins/team-workflow","trust":true}"#,
            r#"{"name":"team-workflow","version":"0.1.0","source":"../plugins/team-workflow"}"#,
            r#"{"name":"team-workflow","version":"0.2.0","source":"./plugins/team-workflow"}"#,
            r#"["team-workflow","./plugins/team-workflow","0.1.0"]"#,
        ] {
            let mut parts = contents(false);
            parts[0].1 = bad.as_bytes().to_vec();
            let source = parse(&archive(parts, |_, _| {})).unwrap();
            assert_eq!(source.reviews().unwrap(), b"raw reviews");
            assert!(source.entry(NAME).is_err());
        }
        for sdk in [false, true] {
            let mut parts = contents(sdk);
            parts[3].1 = contents(!sdk)[3].1.clone();
            assert!(
                parse(&archive(parts, |_, _| {}))
                    .unwrap()
                    .entry(NAME)
                    .is_err()
            );
        }
    }

    #[test]
    fn bound_the_container_and_each_member_before_extraction() {
        let root = private_dir().unwrap();
        let path = root.path().join("large.tar");
        File::create(&path)
            .unwrap()
            .set_len(MAX_TAR as u64 + 1)
            .unwrap();
        assert!(matches!(Offline::open(&path),Err(e) if e==LARGE));
        assert!(Offline::open(root.path()).is_err());
        #[cfg(unix)]
        {
            let link = root.path().join("link.tar");
            fs::write(&path, archive(contents(false), |_, _| {})).unwrap();
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(Offline::open(&link).is_err());
        }
        for (name, limit) in [
            (LISTING, 65536),
            (RELEASE, 65536),
            (REVIEWS, 1048576),
            (MANIFEST, 262144),
            (MAIN, MAX_FRAME),
            (SDK, MAX_FRAME),
        ] {
            let raw = archive(contents(true), |entry, header| {
                if entry == name {
                    header.set_size(limit as u64 + 1)
                }
            });
            assert!(matches!(parse(&raw),Err(e) if e==LARGE), "{name}");
        }
    }
}
