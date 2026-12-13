//! Publishing a cache file and retiring its connection share the same lock.
//! The lock lives outside the files that are replaced or removed.
use super::*;

pub(super) fn lock(folder: &Path) -> Result<fs::File> {
    fs::create_dir_all(folder).map_err(extensions::err)?;
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join("connection.lock"))
        .map_err(extensions::err)?;
    file.lock().map_err(extensions::err)?;
    Ok(file)
}

/// Called once after the connection switch, before publishing the new cache.
/// History attachments have their own copies and are outside this directory.
pub(super) fn purge_cache(folder: &Path) {
    for file in ["cache.json", "offline.json"] {
        let _ = fs::remove_file(folder.join(file));
    }
    for dir in ["details", "screenshots"] {
        let _ = fs::remove_dir_all(folder.join(dir));
    }
}

#[derive(Serialize, Deserialize)]
enum Storage {
    Keychain,
    Fixture,
}

const QUEUE: &str = "pending-secret-deletion";

/// Stage both sides of a replacement before touching the credential store.
/// The atomic connection.json update decides which revision to keep, even
/// after a crash or a failed save. Retry only on an explicit save/disconnect.
pub(super) struct Deletions<'a> {
    folder: &'a Path,
    _lock: &'a fs::File,
}

impl<'a> Deletions<'a> {
    pub(super) fn new(folder: &'a Path, lock: &'a fs::File) -> Self {
        Self {
            folder,
            _lock: lock,
        }
    }

    pub(super) fn stage(&self, cfg: &Config) -> Result<()> {
        stage(self.folder, cfg)
    }
}

fn stage(folder: &Path, cfg: &Config) -> Result<()> {
    if !extensions::valid_id(&cfg.revision) {
        return Err("连接修订无效".into());
    }
    let backend = if isolated_credentials(cfg) {
        Storage::Fixture
    } else {
        Storage::Keychain
    };
    store(&folder.join(QUEUE).join(&cfg.revision), &backend)
}

impl Drop for Deletions<'_> {
    fn drop(&mut self) {
        let paths = model_config::Paths::detect();
        retry(self.folder, |key| {
            model_config::keychain_delete_checked(&paths, key)
        });
    }
}

fn retry(folder: &Path, mut delete: impl FnMut(&str) -> bool) {
    let Ok(queue) = fs::read_dir(folder.join(QUEUE)) else {
        return;
    };
    // Read the unfiltered connection, even if its adapter has since changed.
    // An unreadable config is not evidence that the user disconnected.
    let config = folder.join("connection.json");
    let active = match config.try_exists() {
        Ok(false) => None,
        Ok(true) => {
            let Some(cfg) = read::<Config>(&config, 65536) else {
                return;
            };
            Some(cfg.revision)
        }
        Err(_) => return,
    };
    for item in queue.flatten() {
        let Ok(revision) = item.file_name().into_string() else {
            continue;
        };
        if !extensions::valid_id(&revision) || !item.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Some(storage) = read::<Storage>(&item.path(), 32) else {
            continue;
        };
        let finished = active.as_deref() == Some(&revision)
            || match storage {
                Storage::Keychain => delete(&secret_key(folder, &revision)),
                Storage::Fixture => !fs::remove_file(secret_path(folder, &revision))
                    .is_err_and(|err| err.kind() != std::io::ErrorKind::NotFound),
            };
        if finished {
            let _ = fs::remove_file(item.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            url: "https://example.invalid".into(),
            account: "must-not-be-logged".into(),
            revision: agent_core::ConversationId::new_v4().to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn failed_deletion_is_retried_without_touching_the_new_connection_or_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let old = cfg();
        let mut new = cfg();
        new.adapter = Some("other-adapter".into());
        let expected = secret_key(dir, &old.revision);
        store(&dir.join("connection.json"), &old).unwrap();
        stage(dir, &old).unwrap();
        fs::remove_file(dir.join("connection.json")).unwrap();
        let mut calls = Vec::new();
        retry(dir, |key| {
            calls.push(key.to_owned());
            false
        });
        let pending = dir.join(QUEUE).join(&old.revision);
        assert_eq!(fs::read_to_string(&pending).unwrap(), r#""Keychain""#);
        stage(dir, &new).unwrap();
        store(&dir.join("connection.json"), &new).unwrap();
        store(&dir.join("cache.json"), &new.revision).unwrap();
        retry(dir, |key| {
            calls.push(key.to_owned());
            true
        });
        assert_eq!(calls, [expected.clone(), expected]);
        assert!(dir.join(QUEUE).read_dir().unwrap().next().is_none());
        assert_eq!(
            read::<String>(&dir.join("cache.json"), 256),
            Some(new.revision)
        );
        retry(dir, |_| panic!("already finished"));
    }

    #[test]
    fn failed_publication_retires_only_the_candidate_password() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (old, candidate) = (cfg(), cfg());
        let active = dir.join("connection.json");
        store(&active, &old).unwrap();
        stage(dir, &old).unwrap();
        stage(dir, &candidate).unwrap();
        let mut removed = Vec::new();
        retry(dir, |key| {
            removed.push(key.to_owned());
            true
        });
        assert_eq!(removed, [secret_key(dir, &candidate.revision)]);
        assert_eq!(
            read::<Config>(&active, 65536).unwrap().revision,
            old.revision
        );
        stage(dir, &old).unwrap();
        fs::write(&active, b"{").unwrap();
        retry(dir, |_| panic!("unknown active revision"));
        assert!(dir.join(QUEUE).join(&old.revision).exists());
    }

    #[test]
    fn delayed_cache_writer_rechecks_the_revision_after_retirement() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let active = dir.join("connection.json");
        let (old, new) = (cfg(), cfg());
        store(&active, &old).unwrap();
        let key = old.revision.clone();
        let guard = lock(dir).unwrap();
        std::thread::scope(|scope| {
            let late = scope.spawn(|| {
                let _lock = lock(dir).unwrap();
                read::<Config>(&active, 65536).unwrap().revision == key
            });
            store(&active, &new).unwrap();
            purge_cache(dir);
            drop(guard);
            assert!(!late.join().unwrap());
        });
    }
}
