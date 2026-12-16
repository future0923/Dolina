//! The official index is JSON, not a git checkout. Only a selected package
//! is fetched. Derive both endpoints from a hash, never from a catalog URL.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
};

pub(crate) const URL: &str =
    "https://raw.githubusercontent.com/future0923/dolina-plugins/main/registry.json";
const INVALID: &str = "Dolina 官方插件目录格式无效";
const MAX_INDEX: u64 = 1024 * 1024;

pub(crate) fn market() -> Market {
    Market {
        name: "Dolina 官方".into(),
        url: URL.into(),
    }
}

#[derive(Serialize, Deserialize)]
struct Index {
    schema: u32,
    plugins: Vec<Release>,
}

#[derive(Serialize, Deserialize)]
struct Release {
    id: String,
    name: String,
    description: String,
    version: String,
    platform: String,
    sdk: String,
    desktop: String,
    sha256: String,
    size: u64,
}

fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn parse(data: &[u8], at: u64, offline: bool) -> Result<MarketCatalog> {
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    select(
        data,
        at,
        offline,
        &platform,
        option_env!("DOLINA_DESKTOP_ABI"),
    )
}

fn select(
    data: &[u8],
    at: u64,
    offline: bool,
    platform: &str,
    sdk: Option<&str>,
) -> Result<MarketCatalog> {
    let index: Index = serde_json::from_slice(data).map_err(|_| INVALID)?;
    if index.schema != 1 || index.plugins.len() > 1000 {
        return Err(INVALID.into());
    }
    let mut ids = HashSet::new();
    let mut best = BTreeMap::new();
    for plugin in index.plugins {
        if !ids.insert((
            plugin.id.clone(),
            plugin.platform.clone(),
            plugin.sdk.clone(),
        )) || !crate::plugins::manifest::namespace_id(&plugin.id)
            || !valid_id(&plugin.platform)
            || plugin.name.trim().is_empty()
            || plugin.name.len() > 128
            || plugin.name.chars().any(char::is_control)
            || plugin.description.len() > 2048
            || !hash(&plugin.sha256)
            || !hash(&plugin.desktop)
            || !hash(&plugin.sdk)
            || !(1..=100 * 1024 * 1024).contains(&plugin.size)
        {
            return Err(INVALID.into());
        }
        // Keep a single card per plugin. Prefer the exact runtime over
        // a newer build for a different SDK or operating system.
        let rank = (
            plugin.platform == platform,
            Some(plugin.sdk.as_str()) == sdk,
            semver::Version::parse(&plugin.version).map_err(err)?,
        );
        if best.get(&plugin.id).is_none_or(|(prior, _)| rank > *prior) {
            best.insert(plugin.id.clone(), (rank, plugin));
        }
    }
    let mut items = Vec::new();
    for ((platform_ok, sdk_ok, _), plugin) in best.into_values() {
        let mut source = serde_json::to_value(&plugin).map_err(err)?;
        source["source"] = Value::from("desktop");
        items.push(MarketItem {
            name: plugin.id,
            display_name: Some(plugin.name),
            incompatible: if !platform_ok {
                Some("暂不支持当前平台")
            } else if !sdk_ok {
                Some("需要匹配的 Dolina 版本")
            } else {
                None
            },
            description: plugin.description,
            author: None,
            category: Some(format!("v{}", plugin.version)),
            version: Some(plugin.version),
            source,
        });
    }
    Ok(MarketCatalog {
        items,
        synced_at: at,
        repo: PathBuf::new(),
        market: market(),
        native: true,
        offline,
    })
}

fn fetch(url: &str, limit: u64, seconds: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(seconds))
        .user_agent("Dolina")
        .build()
        .map_err(err)?
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.without_url().to_string())?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() as u64 > limit {
        return Err("插件下载内容超出大小限制".into());
    }
    Ok(bytes)
}

pub(super) fn with_catalog<T>(
    root: &Path,
    force: bool,
    inspect: impl FnOnce(MarketCatalog) -> Result<T>,
) -> Result<T> {
    let cache = market_dir(root, URL).join("registry.json");
    let fresh = fetch(URL, MAX_INDEX, 15).and_then(|data| {
        let catalog = parse(&data, agent_core::now_ms(), false)?;
        Ok((catalog, data))
    });
    match fresh {
        Ok((catalog, data)) => {
            let result = inspect(catalog)?;
            // An unwritable cache must not prevent online browsing.
            let _ = super::super::write_private(&cache, &data);
            Ok(result)
        }
        Err(error) if !force => {
            let fallback = || {
                let meta = cache.metadata().ok()?;
                if meta.len() > MAX_INDEX {
                    return None;
                }
                let at = meta
                    .modified()
                    .ok()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?;
                parse(&fs::read(cache).ok()?, at.as_millis() as u64, true).ok()
            };
            inspect(fallback().ok_or(error)?)
        }
        Err(error) => Err(error),
    }
}

fn verify_archive(item: &MarketItem, data: &[u8]) -> Result<()> {
    if item.source["size"].as_u64() != Some(data.len() as u64)
        || item.source["sha256"] != format!("{:x}", Sha256::digest(data))
    {
        return Err("插件包下载不完整或摘要不符，请刷新市场后重试".into());
    }
    Ok(())
}

fn release_url(item: &MarketItem) -> Result<String> {
    let id = &item.name;
    let version = item.version.as_deref().ok_or(INVALID)?;
    let platform = item.source["platform"].as_str().ok_or(INVALID)?;
    let sdk = item.source["sdk"]
        .as_str()
        .filter(|s| hash(s))
        .ok_or(INVALID)?;
    if !crate::plugins::manifest::namespace_id(id)
        || !valid_id(platform)
        || semver::Version::parse(version).is_err()
    {
        return Err(INVALID.into());
    }
    let tag = format!("{id}-v{version}");
    let asset = format!("{tag}-{platform}-{}.dolina", &sdk[..12]);
    Ok(format!(
        "https://github.com/future0923/dolina-plugins/releases/download/{tag}/{asset}?download=1"
    ))
}

pub(super) fn download(item: &MarketItem) -> Result<tempfile::TempPath> {
    if let Some(reason) = item.incompatible {
        return Err(reason.into());
    }
    let sha = item.source["sha256"]
        .as_str()
        .filter(|s| hash(s))
        .ok_or(INVALID)?;
    let size = item.source["size"].as_u64().ok_or(INVALID)?;
    let release = release_url(item)?;
    let mirror = format!(
        "https://raw.githubusercontent.com/future0923/dolina-plugins/main/packages/{sha}.dolina"
    );
    let bytes = fetch(&release, size, 90).or_else(|_| fetch(&mirror, size, 90))?;
    verify_archive(item, &bytes)?;
    let path = tempfile::Builder::new()
        .suffix(".dolina")
        .tempfile()
        .map_err(err)?
        .into_temp_path();
    fs::write(&path, bytes).map_err(err)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(platform: &str, sdk: &str) -> Value {
        json!({
            "id":"example.release","name":"Example", "description":"QA", "version":"1.0.0",
            "platform":platform,"sdk":sdk,"desktop":"42".repeat(32),
            "sha256":format!("{:x}",Sha256::digest(b"test")), "size":4
        })
    }

    #[test]
    fn pick_one_matching_binary_without_crossing_abi_or_os() {
        let sdk = "12".repeat(32);
        let platforms = [
            "macos-aarch64",
            "macos-x86_64",
            "linux-x86_64",
            "windows-x86_64",
        ];
        let mut entries: Vec<_> = platforms.iter().map(|p| release(p, &sdk)).collect();
        let mut incompatible = release(platforms[0], &"13".repeat(32));
        incompatible["version"] = json!("3.0.0");
        entries.push(incompatible);
        let data = serde_json::to_vec(&json!({"schema":1,"plugins":entries})).unwrap();
        for platform in platforms {
            let catalog = select(&data, 1, false, platform, Some(&sdk)).unwrap();
            let [item] = catalog.items.as_slice() else {
                panic!("one row per plugin")
            };
            assert_eq!(item.source["platform"], platform);
            assert_eq!(item.version.as_deref(), Some("1.0.0"));
            assert!(item.incompatible.is_none());
            assert_eq!(item.display_name(), "Example");
            assert_eq!(
                release_url(item).unwrap(),
                format!(
                    "https://github.com/future0923/dolina-plugins/releases/download/example.release-v1.0.0/example.release-v1.0.0-{platform}-121212121212.dolina?download=1"
                )
            );
            assert!(verify_archive(item, b"test").is_ok());
            assert!(verify_archive(item, b"tEst").is_err());
            assert!(verify_archive(item, b"tes").is_err());
        }
        for (platform, abi) in [("linux-aarch64", Some(sdk.as_str())), (platforms[0], None)] {
            let catalog = select(&data, 1, true, platform, abi).unwrap();
            assert!(catalog.offline);
            assert!(catalog.items[0].incompatible.is_some());
            assert!(download(&catalog.items[0]).is_err());
        }
    }

    #[test]
    fn reject_invalid_or_ambiguous_release() {
        let good = release("macos-x86_64", &"12".repeat(32));
        let index = |plugins| serde_json::to_vec(&json!({"schema":1,"plugins":plugins})).unwrap();
        assert!(parse(&index(vec![good.clone(), good.clone()]), 0, false).is_err());
        for (key, value) in [
            ("sha256", json!("../file")),
            ("size", json!(104857601)),
            ("sdk", json!("")),
            ("id", json!("../id")),
            ("version", json!("latest")),
        ] {
            let mut item = good.clone();
            item[key] = value;
            assert!(parse(&index(vec![item]), 0, false).is_err());
        }
    }
}
