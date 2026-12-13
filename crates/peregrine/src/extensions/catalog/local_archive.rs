//! Local distribution packages use the same uncompressed tar as the publisher
//! command. Never apply archive permissions, links, metadata or path overrides.
use super::{Result, err};
use crate::plugins::manifest::FILE;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::Path,
};

const BLOCK: usize = 512;
const LIMIT: usize = 100 * 1024 * 1024;
const INVALID: &str = "插件包格式无效，请选择完整的 .peregrine 或 .tar 插件包";
const LARGE: &str = "插件包不能超过 100 MiB 或 127 个文件";

pub(super) fn extract(path: &Path, staging: &Path) -> Result<()> {
    if !matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("peregrine" | "tar")
    ) || !path.symlink_metadata().map_err(err)?.is_file()
    {
        return Err(INVALID.into());
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW).bits() as i32);
    }
    let file = options.open(path).map_err(err)?;
    let meta = file.metadata().map_err(err)?;
    if !meta.is_file() || meta.len() > LIMIT as u64 {
        return Err(LARGE.into());
    }
    // Parse and extract from the same immutable buffer. A source replaced while
    // the review dialog is open cannot change the package being installed.
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() as u64 != meta.len() || !bytes.len().is_multiple_of(BLOCK) {
        return Err(INVALID.into());
    }
    let members = members(&bytes)?;
    let raw = members.get(FILE).ok_or(INVALID)?;
    if raw.len() > 256 * 1024 {
        return Err("插件清单超过 256 KiB".into());
    }
    let manifest: Value = serde_json::from_slice(raw).map_err(err)?;
    let mut allowed = BTreeSet::from([FILE]);
    if let Some(files) = manifest.get("files") {
        for item in files.as_array().ok_or(INVALID)? {
            if !allowed.insert(item.as_str().ok_or(INVALID)?) {
                return Err(INVALID.into());
            }
        }
    }
    if manifest["execution"] == "worker" {
        allowed.insert(manifest["main"].as_str().ok_or(INVALID)?);
    }
    if !allowed
        .iter()
        .copied()
        .eq(members.keys().map(String::as_str))
    {
        return Err("插件包文件与清单不符".into());
    }
    // Only package-local service commands and explicitly declared helper
    // programs regain execute bits. Full manifest validation runs next.
    #[cfg(unix)]
    let executables: BTreeSet<_> = manifest["contributes"]["mcpServers"]
        .as_object()
        .into_iter()
        .flat_map(|servers| servers.values())
        .filter_map(|v| v["command"].as_str()?.strip_prefix("${PLUGIN_ROOT}/"))
        .chain(
            manifest["executables"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        )
        .collect();
    for (name, content) in members {
        let destination = staging.join(&name);
        fs::create_dir_all(destination.parent().ok_or(INVALID)?).map_err(err)?;
        let mut out = File::create_new(destination).map_err(err)?;
        out.write_all(content).map_err(err)?;
        #[cfg(unix)]
        if executables.contains(name.as_str()) {
            use std::os::unix::fs::PermissionsExt as _;
            out.set_permissions(fs::Permissions::from_mode(0o755))
                .map_err(err)?;
        }
    }
    Ok(())
}

fn members(bytes: &[u8]) -> Result<BTreeMap<String, &[u8]>> {
    let mut archive = tar::Archive::new(Cursor::new(bytes));
    let mut members = BTreeMap::new();
    let mut seen = BTreeMap::new();
    let mut next = 0;
    // Raw entries expose PAX, GNU long names and sparse headers instead of
    // translating them into apparently regular files.
    for item in archive.entries_with_seek().map_err(err)?.raw(true) {
        let item = item.map_err(err)?;
        if members.len() >= 127 || item.size() > LIMIT as u64 {
            return Err(LARGE.into());
        }
        let header = item.header();
        let extension = if header.as_ustar().is_some() {
            345
        } else if header.as_gnu().is_some() {
            369
        } else {
            return Err(INVALID.into());
        };
        let old = header.as_old();
        let raw = old.name.split(|b| *b == 0).next().ok_or(INVALID)?;
        let name = std::str::from_utf8(raw).map_err(err)?;
        if !header.entry_type().is_file()
            || header.mode().map_err(err)? & !0o777 != 0
            || old.name[raw.len()..]
                .iter()
                .chain(&old.linkname)
                .chain(&header.as_bytes()[extension..])
                .any(|b| *b != 0)
            || item.raw_header_position() != next as u64
            || item.raw_file_position() != (next + BLOCK) as u64
            || name.contains(['\\', ':'])
            || name.chars().any(char::is_control)
            || name.split('/').count() > 17
            || name
                .split('/')
                .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(['.', ' ']))
        {
            return Err(INVALID.into());
        }
        for part in Path::new(name).ancestors().filter_map(Path::to_str) {
            if seen
                .insert(part.to_lowercase(), part.to_owned())
                .is_some_and(|old| old != part)
            {
                return Err(INVALID.into());
            }
        }
        let start = next + BLOCK;
        let end = start + item.size() as usize;
        next = end.next_multiple_of(BLOCK);
        if next > bytes.len()
            || bytes[end..next].iter().any(|b| *b != 0)
            || members
                .insert(name.to_owned(), &bytes[start..end])
                .is_some()
        {
            return Err(INVALID.into());
        }
    }
    if bytes.len() < next + 2 * BLOCK || bytes[next..].iter().any(|b| *b != 0) {
        return Err(INVALID.into());
    }
    Ok(members)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tar::{Builder, EntryType, Header};

    fn append(builder: &mut Builder<Vec<u8>>, name: &str, kind: EntryType, data: &[u8]) {
        let mut header = Header::new_gnu();
        // Construct hostile names without going through the safe path setter.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_mode(0o755);
        header.set_size(data.len() as u64);
        header.set_entry_type(kind);
        header.set_cksum();
        builder.append(&header, data).unwrap();
    }

    fn fixture(extra: &[(&str, EntryType)]) -> Vec<u8> {
        let mut builder = Builder::new(Vec::new());
        append(
            &mut builder,
            FILE,
            EntryType::Regular,
            br#"{"execution":"worker","main":"main.mjs","files":["sdk/mod.mjs"]}"#,
        );
        append(&mut builder, "main.mjs", EntryType::Regular, b"hello");
        append(&mut builder, "sdk/mod.mjs", EntryType::Regular, b"world");
        for (name, kind) in extra {
            append(&mut builder, name, *kind, &[]);
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn rejects_hidden_or_ambiguous_paths_and_nonregular_members() {
        for bad in [
            "../escape",
            "/root",
            "a/../b",
            ".git/config",
            "a//b",
            "a/./b",
            "c:\\file",
            "main.mjs",
            "Main.mjs",
            "SDK/file",
            "main.mjs\0bad",
            "bad ",
            "a/",
        ] {
            assert!(
                members(&fixture(&[(bad, EntryType::Regular)])).is_err(),
                "{bad}"
            );
        }
        for kind in [
            EntryType::Directory,
            EntryType::Symlink,
            EntryType::Link,
            EntryType::Fifo,
            EntryType::GNULongName,
            EntryType::XHeader,
            EntryType::GNUSparse,
        ] {
            assert!(members(&fixture(&[("file", kind)])).is_err(), "{kind:?}");
        }
    }

    #[test]
    fn rejects_truncated_appended_oversized_and_unlisted_inputs() {
        let good = fixture(&[]);
        assert_eq!(members(&good).unwrap().len(), 3);
        assert!(members(&good[..good.len() - BLOCK]).is_err());
        assert!(members(&[good.clone(), good].concat()).is_err());
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("bad.tar");
        fs::write(&path, fixture(&[("extra.mjs", EntryType::Regular)])).unwrap();
        let staged = tempfile::tempdir().unwrap();
        assert!(extract(&path, staged.path()).is_err());
        assert_eq!(fs::read_dir(staged.path()).unwrap().count(), 0);
        File::create(&path)
            .unwrap()
            .set_len(LIMIT as u64 + 1)
            .unwrap();
        assert_eq!(extract(&path, staged.path()).unwrap_err(), LARGE);
    }

    #[test]
    fn accepts_explicit_package_extensions_and_ignores_member_permissions() {
        let temp = tempfile::tempdir().unwrap();
        for ext in ["peregrine", "tar"] {
            let path = temp.path().join(format!("sample plugin.{ext}"));
            fs::write(&path, fixture(&[])).unwrap();
            let staged = tempfile::tempdir().unwrap();
            extract(&path, staged.path()).unwrap();
            let entry = staged.path().join("main.mjs");
            assert_eq!(fs::read(&entry).unwrap(), b"hello");
            assert_eq!(
                fs::read(staged.path().join("sdk/mod.mjs")).unwrap(),
                b"world"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                assert_eq!(entry.metadata().unwrap().permissions().mode() & 0o111, 0);
                let link = path.with_file_name(format!("link.{ext}"));
                std::os::unix::fs::symlink(&path, &link).unwrap();
                assert!(extract(&link, tempfile::tempdir().unwrap().path()).is_err());
            }
        }
    }
}
