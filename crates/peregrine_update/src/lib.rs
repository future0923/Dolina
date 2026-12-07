//! Signed releases and ordered transport fallback. No UI or application data.
mod install;
pub use install::{
    Health, Outcome, Prepared, arguments, available, helper, installed_version,
    prepare_with_progress, take_outcome,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{
    Url,
    blocking::{Client, Response},
};
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_MANIFEST: u64 = 512 * 1024;
const MAX_PAYLOAD: u64 = 1024 * 1024 * 1024;
const CONTEXT: &[u8] = b"Peregrine update manifest v1\n";

pub type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Github,
    Server,
}
impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Github => "GitHub",
            Self::Server => "自有服务器",
        })
    }
}

/// Actual checkpoints from the transport and platform installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Connecting(Source),
    Downloading { received: u64, total: u64 },
    Verifying,
    Unpacking,
    CheckingApplication,
}

#[derive(Clone, Debug)]
pub struct Config {
    github: Option<Url>,
    server: Option<Url>,
    key: [u8; 32],
    current: Version,
    target: String,
    fixture: bool,
}

fn endpoint(input: &str, trailing: bool, fixture: bool) -> Result<Url> {
    let mut url = Url::parse(input).map_err(|_| "更新地址无效".to_owned())?;
    let loopback = fixture
        && url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if (!loopback && url.scheme() != "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("更新地址必须是无凭据的 HTTPS 地址".into());
    }
    if trailing && !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

impl Config {
    /// An unconfigured build cannot download executable content. These settings
    /// are compiled into release builds, never loaded from user-editable files.
    pub fn production(current: &str) -> Result<Option<Self>> {
        Self::new(
            option_env!("PEREGRINE_UPDATE_GITHUB").unwrap_or_default(),
            option_env!("PEREGRINE_UPDATE_SERVER").unwrap_or_default(),
            option_env!("PEREGRINE_UPDATE_PUBLIC_KEY").unwrap_or_default(),
            current,
            false,
        )
    }

    #[cfg(feature = "fixtures")]
    pub fn fixture(github: &str, server: &str, key: &str, current: &str) -> Result<Option<Self>> {
        Self::new(github, server, key, current, true)
    }

    fn new(
        github: &str,
        server: &str,
        key: &str,
        current: &str,
        fixture: bool,
    ) -> Result<Option<Self>> {
        if github.is_empty() && server.is_empty() && key.is_empty() {
            return Ok(None);
        }
        let github = (!github.is_empty())
            .then(|| endpoint(github, true, fixture))
            .transpose()?;
        if github.is_none() {
            return Err("未配置主更新源".into());
        }
        let server = (!server.is_empty())
            .then(|| endpoint(server, true, fixture))
            .transpose()?;
        if !fixture && github.as_ref().and_then(Url::host_str) != Some("github.com") {
            return Err("主更新源必须是 GitHub 仓库".into());
        }
        let key: [u8; 32] = STANDARD
            .decode(key.trim())
            .map_err(|_| "更新公钥无效")?
            .try_into()
            .map_err(|_| "更新公钥无效")?;
        let current = Version::parse(current).map_err(|_| "当前版本无效")?;
        Ok(Some(Self {
            github,
            server,
            key,
            current,
            target: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            fixture,
        }))
    }

    pub fn current(&self) -> String {
        self.current.to_string()
    }
    pub fn fixture_mode(&self) -> bool {
        self.fixture
    }

    fn url(&self, source: Source, version: Option<&Version>, name: &str) -> Option<Url> {
        let (root, path) = match source {
            Source::Github => (
                self.github.as_ref()?,
                version.map_or_else(
                    || format!("releases/latest/download/{name}"),
                    |v| format!("releases/download/v{v}/{name}"),
                ),
            ),
            Source::Server => (
                self.server.as_ref()?,
                version.map_or_else(|| name.to_owned(), |v| format!("releases/v{v}/{name}")),
            ),
        };
        root.join(&path).ok()
    }

    fn sources(&self) -> impl Iterator<Item = Source> {
        [Source::Github, Source::Server]
            .into_iter()
            .filter(|source| match source {
                Source::Github => self.github.is_some(),
                Source::Server => self.server.is_some(),
            })
    }

    fn client(&self) -> Result<Client> {
        let fixture = self.fixture;
        let redirect = reqwest::redirect::Policy::custom(move |attempt| {
            let url = attempt.url();
            let loopback = fixture
                && url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
            if attempt.previous().len() >= 8
                || (!loopback && url.scheme() != "https")
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return attempt.error("unsafe update redirect");
            }
            attempt.follow()
        });
        let mut builder = Client::builder()
            .user_agent("Peregrine-Update/1")
            .connect_timeout(Duration::from_secs(6))
            .redirect(redirect);
        if fixture {
            builder = builder.no_proxy();
        }
        builder.build().map_err(|e| e.to_string())
    }

    pub fn check(&self) -> Result<Option<Offer>> {
        let client = self.client()?;
        let mut errors = Vec::new();
        for source in self.sources() {
            let result = self.get_offer(source, &client);
            match result {
                // A valid primary is authoritative, including no newer release.
                Ok(offer) => return Ok(offer),
                Err(e) => {
                    log_source(source, &e);
                    errors.push(format!("{source}：{e}"));
                }
            }
        }
        Err(errors.join("；"))
    }

    fn fetch_manifest(&self, source: Source, client: &Client) -> Result<(Vec<u8>, Manifest)> {
        let bytes = read_limited(
            fetch(
                client,
                self.url(source, None, "latest.json")
                    .ok_or("更新源未配置")?,
                Duration::from_secs(12),
            )?,
            MAX_MANIFEST,
        )?;
        let manifest = self.verify_manifest(&bytes, true)?;
        Ok((bytes, manifest))
    }

    fn verify_manifest(&self, bytes: &[u8], check_clock: bool) -> Result<Manifest> {
        let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| "版本清单格式无效")?;
        let payload = STANDARD
            .decode(envelope.manifest)
            .map_err(|_| "版本清单编码无效")?;
        let sig = STANDARD
            .decode(envelope.signature)
            .map_err(|_| "版本清单签名格式无效")?;
        let mut signed = CONTEXT.to_vec();
        signed.extend(&payload);
        UnparsedPublicKey::new(&ED25519, self.key)
            .verify(&signed, &sig)
            .map_err(|_| "版本清单验签失败")?;
        let manifest: Manifest =
            serde_json::from_slice(&payload).map_err(|_| "版本信息格式无效")?;
        if manifest.schema != 1
            || manifest.version.build != semver::BuildMetadata::EMPTY
            || !manifest.version.pre.is_empty()
        {
            return Err("不支持的版本清单".into());
        }
        // Clock skew is tolerated; an arbitrarily old mirror is not a live feed.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "系统时间无效")?
            .as_secs();
        if check_clock
            && (manifest.expires <= manifest.published
                || now > manifest.expires
                || manifest.published > now.saturating_add(300))
        {
            return Err("版本清单已过期或系统时间不正确".into());
        }
        Ok(manifest)
    }

    /// Server-side copier. Use a scoped account that owns only the download
    /// directory; the mirror needs a public key, never the signing private key.
    pub fn mirror_from(github: &str, key: &str, root: &Path) -> Result<Version> {
        let cfg = Self::new(github, "", key, "0.0.0", false)?.ok_or("未配置 GitHub 或公钥")?;
        cfg.sync_mirror(root)
    }

    fn sync_mirror(&self, root: &Path) -> Result<Version> {
        let client = self.client()?;
        let (bytes, manifest) = self.fetch_manifest(Source::Github, &client)?;
        let release_path = root.join("releases");
        let live = root.join("latest.json");
        if let Ok(previous) = fs::read(&live) {
            if let Ok(previous) = self.verify_manifest(&previous, false) {
                if previous.version > manifest.version {
                    return Err("GitHub 版本低于镜像已发布版本，拒绝覆盖".into());
                }
            }
        }
        if manifest.assets.is_empty() || manifest.assets.len() > 32 {
            return Err("发布资源数量无效".into());
        }
        let mut filenames = std::collections::BTreeSet::new();
        if !manifest
            .assets
            .iter()
            .all(|a| valid_asset(a) && filenames.insert(&a.name))
        {
            return Err("发布资源信息无效".into());
        }
        io_result(fs::create_dir_all(&release_path))?;
        let release = release_path.join(format!("v{}", manifest.version));
        if release.exists() {
            // Immutable version directories: publishing different contents
            // under an existing tag is an error, not an in-place overwrite.
            for asset in &manifest.assets {
                verify_file(&release.join(&asset.name), asset)?;
            }
        } else {
            let staging = io_result(tempfile::tempdir_in(&release_path))?;
            for asset in &manifest.assets {
                let url = self
                    .url(Source::Github, Some(&manifest.version), &asset.name)
                    .ok_or("GitHub 未配置")?;
                let file = download_one(&client, url, staging.path(), asset, &|_| {})?;
                published_permissions(file.path(), false)?;
                file.persist(staging.path().join(&asset.name))
                    .map_err(|e| e.to_string())?;
            }
            published_permissions(staging.path(), true)?;
            io_result(fs::rename(staging.path(), release))?;
        }
        let mut file = io_result(tempfile::NamedTempFile::new_in(root))?;
        io_result(file.write_all(&bytes))?;
        io_result(file.as_file().sync_all())?;
        published_permissions(file.path(), false)?;
        file.persist(&live).map_err(|e| e.to_string())?;
        Ok(manifest.version)
    }

    fn get_offer(&self, source: Source, client: &Client) -> Result<Option<Offer>> {
        let (_, manifest) = self.fetch_manifest(source, client)?;
        if manifest.version <= self.current {
            return Ok(None);
        }
        let mut matches = manifest
            .assets
            .into_iter()
            .filter(|asset| asset.target == self.target);
        let asset = matches.next().ok_or("该版本缺少此设备的更新包")?;
        if matches.next().is_some() || !valid_asset(&asset) {
            return Err("更新包信息无效".into());
        }
        let extension = match std::env::consts::OS {
            "macos" => ".zip",
            "windows" => ".exe",
            "linux" => ".bin",
            _ => return Err("当前平台不支持应用内更新".into()),
        };
        if !asset.name.ends_with(extension) {
            return Err("更新包类型不匹配".into());
        }
        let mut releases: std::collections::BTreeMap<_, _> = manifest
            .releases
            .into_iter()
            .filter(|note| {
                note.version > self.current
                    && note.version < manifest.version
                    && note.version.pre.is_empty()
                    && note.version.build.is_empty()
            })
            .map(|note| (note.version, note.notes))
            .collect();
        releases.insert(manifest.version.clone(), manifest.notes);
        Ok(Some(Offer {
            version: manifest.version,
            releases: releases
                .into_iter()
                .rev()
                .map(|(version, notes)| ReleaseNote { version, notes })
                .collect(),
            asset,
            source,
        }))
    }

    pub fn download(&self, offer: &Offer, cache: &Path) -> Result<Package> {
        self.download_with_progress(offer, cache, &|_| {})
    }

    pub fn download_with_progress(
        &self,
        offer: &Offer,
        cache: &Path,
        progress: &impl Fn(Progress),
    ) -> Result<Package> {
        let client = self.client()?;
        io_result(fs::create_dir_all(cache))?;
        let mut errors = Vec::new();
        // Preserve GitHub priority even when the manifest itself came from the fallback.
        for source in self.sources() {
            let Some(url) = self.url(source, Some(&offer.version), &offer.asset.name) else {
                continue;
            };
            progress(Progress::Connecting(source));
            match download_one(&client, url, cache, &offer.asset, progress) {
                Ok(file) => return Ok(Package { file, source }),
                Err(e) => {
                    log_source(source, &e);
                    errors.push(format!("{source}：{e}"));
                }
            }
        }
        Err(errors.join("；"))
    }
}

fn log_source(source: Source, reason: &str) {
    eprintln!("Peregrine updater [{source}]: {reason}");
}

#[derive(Deserialize)]
struct Envelope {
    manifest: String,
    signature: String,
}

#[derive(Deserialize, Serialize)]
pub struct Manifest {
    pub schema: u32,
    pub version: Version,
    pub published: u64,
    pub expires: u64,
    pub notes: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub releases: Vec<ReleaseNote>,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReleaseNote {
    pub version: Version,
    pub notes: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Asset {
    pub target: String,
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug)]
pub struct Offer {
    pub version: Version,
    pub releases: Vec<ReleaseNote>,
    pub asset: Asset,
    pub source: Source,
}

pub struct Package {
    file: tempfile::NamedTempFile,
    pub source: Source,
}
impl Package {
    pub fn path(&self) -> &Path {
        self.file.path()
    }
}

fn valid_asset(asset: &Asset) -> bool {
    valid_filename(&asset.name)
        && (1..=MAX_PAYLOAD).contains(&asset.size)
        && asset.sha256.len() == 64
        && asset.sha256.bytes().all(|b| b.is_ascii_hexdigit())
}

fn published_permissions(_path: &Path, _directory: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        io_result(fs::set_permissions(
            _path,
            fs::Permissions::from_mode(if _directory { 0o755 } else { 0o644 }),
        ))?;
    }
    Ok(())
}

fn verify_file(path: &Path, asset: &Asset) -> Result<()> {
    let mut file = io_result(fs::File::open(path))?;
    if io_result(file.metadata())?.len() != asset.size {
        return Err(format!("镜像中已有同名但大小不同的资产：{}", asset.name));
    }
    let mut hash = Sha256::new();
    io_result(io::copy(&mut file, &mut hash))?;
    if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(&asset.sha256) {
        return Err(format!("镜像中已有同名但哈希不同的资产：{}", asset.name));
    }
    Ok(())
}

fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 140
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn fetch(client: &Client, url: Url, timeout: Duration) -> Result<Response> {
    let response = client.get(url).timeout(timeout).send().map_err(|e| {
        if e.is_timeout() {
            "连接超时"
        } else {
            "连接失败"
        }
        .to_owned()
    })?;
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(format!("HTTP {}", response.status().as_u16()))
    }
}

fn read_limited(response: Response, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    io_result(response.take(limit + 1).read_to_end(&mut bytes))?;
    if bytes.len() as u64 > limit {
        Err("版本清单过大".into())
    } else {
        Ok(bytes)
    }
}

fn download_one(
    client: &Client,
    url: Url,
    cache: &Path,
    asset: &Asset,
    progress: &impl Fn(Progress),
) -> Result<tempfile::NamedTempFile> {
    let mut response = fetch(client, url, Duration::from_secs(300))?.take(asset.size + 1);
    let mut file = io_result(tempfile::NamedTempFile::new_in(cache))?;
    let mut hash = Sha256::new();
    let mut total = 0;
    progress(Progress::Downloading {
        received: 0,
        total: asset.size,
    });
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = io_result(response.read(&mut buf))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > asset.size {
            return Err("更新包大小与签名清单不符".into());
        }
        hash.update(&buf[..n]);
        io_result(file.write_all(&buf[..n]))?;
        progress(Progress::Downloading {
            received: total,
            total: asset.size,
        });
    }
    progress(Progress::Verifying);
    if total != asset.size || !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(&asset.sha256)
    {
        return Err("更新包校验失败".into());
    }
    io_result(file.as_file().sync_all())?;
    Ok(file)
}

fn io_result<T>(result: io::Result<T>) -> Result<T> {
    result.map_err(|e| e.to_string())
}

pub fn cache_dir(data: &Path) -> PathBuf {
    data.join("updates")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{
        rand::SystemRandom,
        signature::{Ed25519KeyPair, KeyPair},
    };
    use std::{
        collections::HashMap,
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };

    struct TestServer {
        address: String,
        stop: Arc<AtomicBool>,
        hits: Arc<Mutex<Vec<String>>>,
        task: Option<thread::JoinHandle<()>>,
    }
    impl TestServer {
        fn new(routes: HashMap<String, Vec<u8>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let hits = Arc::new(Mutex::new(Vec::new()));
            let cancelled = stop.clone();
            let requests = hits.clone();
            let task = thread::spawn(move || {
                'accept: while !cancelled.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            // Ignore idle/preconnected or disconnected sockets; they
                            // are not test requests and shouldn't take down the fixture.
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_read_timeout(Some(Duration::from_secs(1)))
                                .unwrap();
                            let mut input = BufReader::new(&socket);
                            let mut first = String::new();
                            if !input.read_line(&mut first).is_ok_and(|n| n > 0) {
                                continue;
                            }
                            loop {
                                let mut line = String::new();
                                match input.read_line(&mut line) {
                                    Ok(n) if n > 0 && !line.trim().is_empty() => {}
                                    Ok(n) if n > 0 => break,
                                    _ => continue 'accept,
                                }
                            }
                            let path = first
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or_default()
                                .to_owned();
                            let (status, body): (_, &[u8]) = routes
                                .get(&path)
                                .map_or(("404 Not Found", &[]), |data| ("200 OK", data.as_slice()));
                            requests.lock().unwrap().push(path);
                            let _ = write!(socket, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
                                .and_then(|_| socket.write_all(body));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5))
                        }
                        Err(e) => panic!("{e}"),
                    }
                }
            });
            Self {
                address,
                stop,
                hits,
                task: Some(task),
            }
        }
        fn seen(&self) -> Vec<String> {
            self.hits.lock().unwrap().clone()
        }
    }
    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.task.take().unwrap().join().unwrap();
        }
    }

    fn setup(data: &[u8]) -> (Ed25519KeyPair, Asset) {
        let bytes = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(bytes.as_ref()).unwrap();
        let suffix = if cfg!(target_os = "macos") {
            "zip"
        } else if cfg!(windows) {
            "exe"
        } else {
            "bin"
        };
        let asset = Asset {
            target: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            name: format!("test.{suffix}"),
            size: data.len() as u64,
            sha256: format!("{:x}", Sha256::digest(data)),
        };
        (pair, asset)
    }
    fn envelope(pair: &Ed25519KeyPair, asset: Asset, version: &str) -> Vec<u8> {
        with_history(pair, asset, version, &[])
    }

    fn with_history(
        pair: &Ed25519KeyPair,
        asset: Asset,
        version: &str,
        history: &[&str],
    ) -> Vec<u8> {
        let published = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let bytes = serde_json::to_vec(&Manifest {
            schema: 1,
            version: Version::parse(version).unwrap(),
            published,
            expires: published + 300,
            notes: "signed release notes".into(),
            releases: history
                .iter()
                .map(|v| ReleaseNote {
                    version: Version::parse(v).unwrap(),
                    notes: format!("notes of {v}"),
                })
                .collect(),
            assets: vec![asset],
        })
        .unwrap();
        let mut signed = CONTEXT.to_vec();
        signed.extend(&bytes);
        serde_json::to_vec(&serde_json::json!({"manifest": STANDARD.encode(bytes), "signature": STANDARD.encode(pair.sign(&signed))})).unwrap()
    }
    fn config(github: &TestServer, server: &TestServer, key: &Ed25519KeyPair) -> Config {
        Config::new(
            &format!("{}/repo", github.address),
            &server.address,
            &STANDARD.encode(key.public_key()),
            "0.1.0",
            true,
        )
        .unwrap()
        .unwrap()
    }
    const PRIMARY: &str = "/repo/releases/latest/download/latest.json";

    #[test]
    fn github_is_authoritative_when_no_newer_version() {
        let (key, asset) = setup(b"bytes");
        let github =
            TestServer::new([(PRIMARY.into(), envelope(&key, asset.clone(), "0.1.0"))].into());
        let server =
            TestServer::new([("/latest.json".into(), envelope(&key, asset, "0.2.0"))].into());
        assert!(config(&github, &server, &key).check().unwrap().is_none());
        assert!(server.seen().is_empty());
    }

    #[test]
    fn prefers_github_for_both_metadata_and_payload() {
        let data = b"synthetic payload";
        let (key, asset) = setup(data);
        let github = TestServer::new(
            [
                (PRIMARY.into(), envelope(&key, asset.clone(), "0.2.0")),
                (
                    format!("/repo/releases/download/v0.2.0/{}", asset.name),
                    data.to_vec(),
                ),
            ]
            .into(),
        );
        let server = TestServer::new(HashMap::new());
        let config = config(&github, &server, &key);
        let offer = config.check().unwrap().unwrap();
        assert_eq!(offer.source, Source::Github);
        assert_eq!(offer.releases[0].notes, "signed release notes");
        let cache = tempfile::tempdir().unwrap();
        let package = config.download(&offer, cache.path()).unwrap();
        assert_eq!(package.source, Source::Github);
        assert_eq!(fs::read(package.path()).unwrap(), data);
        assert!(server.seen().is_empty());
    }

    #[test]
    fn github_manifest_failure_falls_back_but_payload_still_prefers_github() {
        let data = b"synthetic fallback manifest";
        let (key, asset) = setup(data);
        let github = TestServer::new(
            [(
                format!("/repo/releases/download/v0.2.0/{}", asset.name),
                data.to_vec(),
            )]
            .into(),
        );
        let server =
            TestServer::new([("/latest.json".into(), envelope(&key, asset, "0.2.0"))].into());
        let config = config(&github, &server, &key);
        let offer = config.check().unwrap().unwrap();
        assert_eq!(offer.source, Source::Server);
        assert_eq!(
            config
                .download(&offer, tempfile::tempdir().unwrap().path())
                .unwrap()
                .source,
            Source::Github
        );
    }

    #[test]
    fn rejects_bad_primary_signature_and_corrupt_payload_then_falls_back() {
        let data = b"synthetic fallback bytes";
        let (key, asset) = setup(data);
        let (untrusted, _) = setup(data);
        let github = TestServer::new(
            [
                (PRIMARY.into(), envelope(&untrusted, asset.clone(), "9.9.9")),
                (
                    format!("/repo/releases/download/v0.2.0/{}", asset.name),
                    vec![b'x'; data.len()],
                ),
            ]
            .into(),
        );
        let server = TestServer::new(
            [
                (
                    "/latest.json".into(),
                    envelope(&key, asset.clone(), "0.2.0"),
                ),
                (format!("/releases/v0.2.0/{}", asset.name), data.to_vec()),
            ]
            .into(),
        );
        let config = config(&github, &server, &key);
        let offer = config.check().unwrap().unwrap();
        assert_eq!(offer.version.to_string(), "0.2.0");
        assert_eq!(offer.source, Source::Server);
        let cache = tempfile::tempdir().unwrap();
        let package = config.download(&offer, cache.path()).unwrap();
        assert_eq!(package.source, Source::Server);
        assert_eq!(fs::read(package.path()).unwrap(), data);
        assert_eq!(github.seen().len(), 2);
        assert_eq!(server.seen().len(), 2);
    }

    #[test]
    fn mirror_publishes_manifest_only_after_verified_assets_are_in_place() {
        let payload = b"synthetic mirror fixture";
        let (key, asset) = setup(payload);
        let latest = envelope(&key, asset.clone(), "0.2.0");
        let route = format!("/repo/releases/download/v0.2.0/{}", asset.name);
        let github = TestServer::new(
            [
                (PRIMARY.into(), latest.clone()),
                (route.clone(), payload.to_vec()),
            ]
            .into(),
        );
        let server = TestServer::new(HashMap::new());
        let config = config(&github, &server, &key);
        let mirror = tempfile::tempdir().unwrap();
        let root = mirror.path();
        assert_eq!(config.sync_mirror(root).unwrap().to_string(), "0.2.0");
        assert_eq!(fs::read(root.join("latest.json")).unwrap(), latest);
        assert_eq!(
            fs::read(root.join("releases/v0.2.0").join(&asset.name)).unwrap(),
            payload
        );

        let missing =
            TestServer::new([(PRIMARY.into(), envelope(&key, asset.clone(), "0.3.0"))].into());
        let missing_config = Config::new(
            &format!("{}/repo", missing.address),
            "",
            &STANDARD.encode(key.public_key()),
            "0.1.0",
            true,
        )
        .unwrap()
        .unwrap();
        assert!(missing_config.sync_mirror(root).is_err());
        assert_eq!(fs::read(root.join("latest.json")).unwrap(), latest);
        assert!(!root.join("releases/v0.3.0").exists());
    }

    #[test]
    fn signed_history_lists_only_versions_between_installed_and_target() {
        let (key, asset) = setup(b"payload");
        let github = TestServer::new(
            [(
                PRIMARY.into(),
                with_history(
                    &key,
                    asset,
                    "0.2.0",
                    &[
                        "0.1.1",
                        "0.0.9",
                        "0.1.0",
                        "0.1.2",
                        "0.2.0",
                        "0.4.0",
                        "0.1.3-rc.1",
                    ],
                ),
            )]
            .into(),
        );
        let empty = TestServer::new(HashMap::new());
        let offer = config(&github, &empty, &key).check().unwrap().unwrap();
        let versions: Vec<_> = offer
            .releases
            .iter()
            .map(|note| note.version.to_string())
            .collect();
        assert_eq!(versions, ["0.2.0", "0.1.2", "0.1.1"]);
        assert_eq!(offer.releases[0].notes, "signed release notes");
    }

    #[test]
    fn reports_byte_progress_and_verification_in_order_after_fallback() {
        let data = b"download with progress";
        let (key, asset) = setup(data);
        let github =
            TestServer::new([(PRIMARY.into(), envelope(&key, asset.clone(), "0.2.0"))].into());
        let server =
            TestServer::new([(format!("/releases/v0.2.0/{}", asset.name), data.to_vec())].into());
        let config = config(&github, &server, &key);
        let offer = config.check().unwrap().unwrap();
        let seen = Mutex::new(Vec::new());
        let cache = tempfile::tempdir().unwrap();
        assert_eq!(
            config
                .download_with_progress(&offer, cache.path(), &|step| seen
                    .lock()
                    .unwrap()
                    .push(step))
                .unwrap()
                .source,
            Source::Server
        );
        let size = data.len() as u64;
        assert_eq!(
            seen.into_inner().unwrap(),
            [
                Progress::Connecting(Source::Github),
                Progress::Connecting(Source::Server),
                Progress::Downloading {
                    received: 0,
                    total: size
                },
                Progress::Downloading {
                    received: size,
                    total: size
                },
                Progress::Verifying,
            ]
        );
    }
}
