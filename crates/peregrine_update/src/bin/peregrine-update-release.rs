//! Generate a release key offline, or sign an envelope around a version
//! manifest. Neither mode publishes files or contacts a network.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use peregrine_update::{Asset, Config, Manifest, ReleaseNote};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair as _},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const ASSETS: [(&str, &str); 6] = [
    ("macos-aarch64", "peregrine-macos-aarch64.zip"),
    ("macos-x86_64", "peregrine-macos-x86_64.zip"),
    ("windows-aarch64", "peregrine-windows-aarch64.exe"),
    ("windows-x86_64", "peregrine-windows-x86_64.exe"),
    ("linux-aarch64", "peregrine-linux-aarch64.bin"),
    ("linux-x86_64", "peregrine-linux-x86_64.bin"),
];

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|s| s.to_str()) {
        Some("keygen") if args.len() == 2 => {
            let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "random generation failed")?;
            let mut opt = fs::OpenOptions::new();
            opt.create_new(true).write(true);
            #[cfg(unix)]
            { use std::os::unix::fs::OpenOptionsExt as _; opt.mode(0o600); }
            let mut file = opt.open(&args[1])?;
            file.write_all(secret.as_ref())?;
            file.sync_all()?;
            let pair = Ed25519KeyPair::from_pkcs8(secret.as_ref()).map_err(|_| "invalid generated key")?;
            println!("{}", STANDARD.encode(pair.public_key()));
        }
        Some("manifest") if matches!(args.len(), 4 | 5) => {
            let version = semver::Version::parse(args[1].to_str().ok_or("invalid version")?)?;
            if !version.pre.is_empty() || !version.build.is_empty() { return Err("stable releases require MAJOR.MINOR.PATCH".into()); }
            let notes = fs::read_to_string(&args[2])?;
            if notes.len() > 32_768 { return Err("release notes exceed 32 KiB".into()); }
            let dir = Path::new(&args[3]);
            let key = if let Some(path) = std::env::var_os("PEREGRINE_UPDATE_SIGNING_KEY_FILE") {
                fs::read(path)?
            } else {
                STANDARD.decode(std::env::var("PEREGRINE_UPDATE_SIGNING_KEY")?.trim())?
            };
            let pair = Ed25519KeyPair::from_pkcs8(&key).map_err(|_| "invalid Ed25519 PKCS#8 private key")?;
            let mut assets = Vec::new();
            for (target, name) in ASSETS {
                let path = dir.join(name);
                if !path.is_file() { continue; }
                let mut file = fs::File::open(path)?;
                let size = file.metadata()?.len();
                if size == 0 || size > 1024 * 1024 * 1024 { return Err(format!("unexpected size: {name}").into()); }
                let mut hash = Sha256::new();
                let mut buf = [0; 64 * 1024];
                loop { let n = file.read(&mut buf)?; if n == 0 { break; } hash.update(&buf[..n]); }
                assets.push(Asset { target: target.into(), name: name.into(), size, sha256: format!("{:x}", hash.finalize()) });
            }
            if assets.is_empty() { return Err("no compatible release assets found".into()); }
            let mut releases = Vec::new();
            if let Some(history) = args.get(4) {
                for item in fs::read_dir(history)? {
                    let path = item?.path();
                    if path.extension().and_then(|x| x.to_str()) != Some("md") { continue; }
                    let Some(stem) = path.file_stem().and_then(|x| x.to_str()) else { continue; };
                    let v = semver::Version::parse(stem.trim_start_matches('v'))?;
                    if v < version && v.pre.is_empty() && v.build.is_empty() {
                        let note = fs::read_to_string(&path)?;
                        releases.push(ReleaseNote { version: v, notes: note });
                    }
                }
                releases.sort_by(|a, b| b.version.cmp(&a.version));
                if releases.windows(2).any(|w| w[0].version == w[1].version) { return Err("duplicate release notes version".into()); }
            }
            let published = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            let bytes = serde_json::to_vec(&Manifest { schema: 1, version, published, expires: published + 365 * 86_400, notes, releases, assets })?;
            if base64::encoded_len(bytes.len(), true).unwrap_or(usize::MAX) > 500_000 { return Err("signed history is too large; archive older release notes".into()); }
            let mut signed = b"Peregrine update manifest v1\n".to_vec();
            signed.extend(&bytes);
            let signature = STANDARD.encode(pair.sign(&signed));
            serde_json::to_writer(io::stdout(), &serde_json::json!({"manifest": STANDARD.encode(bytes), "signature": signature}))?;
            println!();
        }
        Some("mirror") if args.len() == 2 => {
            let github = std::env::var("PEREGRINE_UPDATE_GITHUB")?;
            let public_key = std::env::var("PEREGRINE_UPDATE_PUBLIC_KEY")?;
            let version = Config::mirror_from(&github, &public_key, Path::new(&args[1]))?;
            println!("mirrored v{version}");
        }
        Some("probe") if args.len() == 1 => {
            let version = std::env::var("PEREGRINE_UPDATE_PROBE_VERSION").unwrap_or_else(|_| "0.0.0".into());
            let config = Config::production(&version)?.ok_or("probe requires build-time update configuration")?;
            let offer = config.check()?.ok_or("no update available for probe")?;
            let temp = tempfile::tempdir()?;
            let package = config.download(&offer, temp.path())?;
            println!("{} manifest={} payload={}", offer.version, offer.source, package.source);
        }
        _ => return Err("usage: peregrine-update-release keygen FILE | manifest VERSION NOTES ASSET_DIR [HISTORY_DIR] | mirror ROOT | probe".into()),
    }
    Ok(())
}
