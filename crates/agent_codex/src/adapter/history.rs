//! Dolina owns its Codex history. Share configuration, never the thread
//! index or rollouts. An explicit export creates an independent native fork.
use super::{CODEX, Probe, home};
use agent_core::{AgentAdapter, NativeResume, Spawn};
use serde_json::json;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

fn native_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".codex"))
}
fn private_home() -> PathBuf {
    agent_core::data_dir().join("codex-home")
}

pub fn is_managed(reference: &NativeResume) -> bool {
    let Some(path) = reference.path() else {
        return false;
    };
    let sessions = private_home().join("sessions");
    // Session metadata stores canonical paths even if DOLINA_DATA_DIR
    // itself was supplied through a symlink (for example /tmp on macOS).
    path.starts_with(&sessions)
        || sessions
            .canonicalize()
            .is_ok_and(|root| path.starts_with(root))
}

pub fn managed_home() -> io::Result<PathBuf> {
    let dir = private_home();
    prepare(&native_home(), &dir)?;
    Ok(dir)
}

fn prepare(native: &Path, dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    if dir.is_symlink()
        || dir.join("sessions").is_symlink()
        || native.canonicalize().ok().as_ref() == Some(&dir.canonicalize()?)
    {
        return Err(io::Error::other("Codex 会话目录没有隔离"));
    }
    // Never copy tokens or link the whole home. The CLI may rotate auth.json
    // via an atomic rename. A file it has taken ownership of must not be overwritten.
    for name in [
        "auth.json",
        "config.toml",
        "AGENTS.md",
        "AGENTS.override.md",
        "skills",
        "rules",
        "agents",
        "plugins",
        "vendor_imports",
        "models_cache.json",
        "magpie-desktop-models.json",
    ] {
        let from = native.join(name);
        let to = dir.join(name);
        if to.is_symlink() {
            // A changed CODEX_HOME must never silently use another profile.
            if fs::read_link(&to)? != from {
                return Err(io::Error::other("Codex 配置目录已变更，请检查 CODEX_HOME"));
            }
            continue;
        }
        if !from.exists() || to.exists() {
            continue;
        }
        #[cfg(unix)]
        let link = std::os::unix::fs::symlink(&from, &to);
        #[cfg(windows)]
        let link = if from.is_dir() {
            std::os::windows::fs::symlink_dir(&from, &to)
        } else {
            std::os::windows::fs::symlink_file(&from, &to)
        };
        if let Err(e) = link
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
    }
    Ok(())
}

pub(super) fn isolate(spec: &mut Spawn, dir: &Path) {
    for key in ["CODEX_HOME", "CODEX_SQLITE_HOME"] {
        spec.env
            .push((key.into(), dir.to_string_lossy().into_owned()));
    }
}

pub(super) fn probe_for(program: &Path, reference: &NativeResume) -> Result<Probe, String> {
    let dir = is_managed(reference)
        .then(managed_home)
        .transpose()
        .map_err(|e| e.to_string())?;
    Probe::connect(program, true, dir.as_deref())
}

fn contains_rollout(dir: &Path, id: &str) -> io::Result<bool> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let suffix = format!("-{id}.jsonl");
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(&suffix) {
            return Ok(true);
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(io::Error::other("无法确认 Codex 会话目录中的链接"));
        }
        if kind.is_dir() && contains_rollout(&entry.path(), id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn missing_copy(home: &Path, id: &str, error: &str) -> io::Result<bool> {
    Ok((error == format!("thread not loaded: {id}")
        || error == format!("thread not found: {id}")
        || error == format!("no rollout found for thread id {id}"))
        && !contains_rollout(&home.join("sessions"), id)?
        && !contains_rollout(&home.join("archived_sessions"), id)?)
}

pub fn show_in_codex(program: &Path, reference: &NativeResume, title: &str) -> io::Result<String> {
    let id = CODEX.resume_argument(reference)?;
    if !is_managed(reference) {
        return Ok(id);
    }
    let private = managed_home()?;
    let native = native_home();
    let receipts = private.join("exports");
    fs::create_dir_all(&receipts)?;
    let receipt = receipts.join(&id);
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(receipt.with_extension("lock"))?;
    lock.try_lock()
        .map_err(|_| io::Error::other("正在生成 Codex 副本"))?;
    let mut target = Probe::open(program).map_err(io::Error::other)?;
    let cached = match fs::read_to_string(&receipt) {
        Ok(saved) => {
            let saved = uuid::Uuid::parse_str(&saved)
                .map_err(io::Error::other)?
                .to_string();
            match target.call(
                "thread/read",
                json!({"threadId":saved,"includeTurns":false}),
            ) {
                Ok(read) => {
                    // A stale native index can return success and a deleted path.
                    let path = read["thread"]["path"].as_str().map(Path::new);
                    if read["thread"]["id"] == saved
                        && let Some(path) = path
                        && path.starts_with(native.join("sessions"))
                        && path.file_name().is_some_and(|n| {
                            n.to_string_lossy().ends_with(&format!("-{saved}.jsonl"))
                        })
                        && !path.try_exists()?
                        && !contains_rollout(&native.join("sessions"), &saved)?
                        && !contains_rollout(&native.join("archived_sessions"), &saved)?
                    {
                        None
                    } else {
                        Some((saved, read))
                    }
                }
                Err(e) if missing_copy(&native, &saved, &e)? => None,
                Err(e) => return Err(io::Error::other(e)),
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let (exported, read) = match cached {
        Some(found) => found,
        None => {
            let mut source = probe_for(program, reference).map_err(io::Error::other)?;
            // Let Codex assign the ID and provider. A Dolina-injected provider
            // only exists while its local bridge is running.
            let result = source
                .call(
                    "thread/fork",
                    json!({
                        "threadId":id, "ephemeral":false, "deferGoalContinuation":true,
                        "excludeTurns":true, "sandbox":"read-only","approvalPolicy":"never"
                    }),
                )
                .map_err(io::Error::other)?;
            let thread = &result["thread"];
            let new_id = thread["id"]
                .as_str()
                .filter(|s| *s != id && uuid::Uuid::parse_str(s).is_ok())
                .ok_or_else(|| io::Error::other("Codex 没有返回独立副本"))?;
            let path = thread["path"]
                .as_str()
                .map(Path::new)
                .ok_or_else(|| io::Error::other("Codex 副本没有文件"))?;
            let path = path.canonicalize()?;
            let relative = path
                .strip_prefix(private.join("sessions").canonicalize()?)
                .map_err(io::Error::other)?;
            if !relative
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(&format!("-{new_id}.jsonl")))
            {
                return Err(io::Error::other("Codex 副本路径与会话不匹配"));
            }
            // Check the actual fork before putting anything in the native home.
            // Some CLIs create a reference to the private parent instead.
            use io::BufRead as _;
            let header = io::BufReader::new(fs::File::open(&path)?)
                .lines()
                .next()
                .ok_or_else(|| io::Error::other("Codex 副本尚未写入"))??;
            let meta: serde_json::Value = serde_json::from_str(&header)?;
            if meta["type"] != "session_meta"
                || meta["payload"]["id"] != new_id
                || !meta["payload"]["history_base"].is_null()
            {
                return Err(io::Error::other("Codex 未生成可独立打开的完整会话副本"));
            }
            let destination = native.join("sessions").join(relative);
            let parent = destination.parent().unwrap();
            fs::create_dir_all(parent)?;
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            if io::copy(&mut fs::File::open(path)?, &mut tmp)? == 0 {
                return Err(io::Error::other("Codex 副本尚未写入"));
            }
            // Only publish a complete file. Keep a receipt for repeat clicks
            // even if the native index is slow to acknowledge the first read.
            use io::Write as _;
            let mut saved = tempfile::NamedTempFile::new_in(&receipts)?;
            saved.write_all(new_id.as_bytes())?;
            tmp.persist_noclobber(destination).map_err(|e| e.error)?;
            saved.persist(&receipt).map_err(|e| e.error)?;
            let read = target
                .call(
                    "thread/read",
                    json!({"threadId":new_id,"includeTurns":false}),
                )
                .map_err(io::Error::other)?;
            (new_id.to_owned(), read)
        }
    };
    if read["thread"]["id"] != exported {
        return Err(io::Error::other("无法确认 Codex 副本"));
    }
    if read["thread"]["name"].is_null() && !title.trim().is_empty() {
        target
            .call(
                "thread/name/set",
                json!({"threadId":exported, "name":title}),
            )
            .map_err(io::Error::other)?;
    }
    Ok(exported)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_storage_links_config_but_never_native_history() {
        let root = tempfile::tempdir().unwrap();
        let native = root.path().join("native");
        let private = root.path().join("private");
        fs::create_dir_all(native.join("sessions")).unwrap();
        fs::write(native.join("config.toml"), "# existing settings").unwrap();
        fs::write(native.join("state_5.sqlite"), "native").unwrap();
        prepare(&native, &private).unwrap();
        prepare(&native, &private).unwrap();
        assert_eq!(
            fs::read_to_string(private.join("config.toml")).unwrap(),
            "# existing settings"
        );
        assert!(!private.join("sessions").exists());
        assert!(!private.join("state_5.sqlite").exists());
        assert!(prepare(&native, &native).is_err());
        assert!(prepare(&root.path().join("different-account"), &private).is_err());
    }

    #[test]
    fn only_confirmed_missing_exports_are_replaced() {
        let root = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let error = format!("thread not loaded: {id}");
        assert!(missing_copy(root.path(), &id, &error).unwrap());
        assert!(!missing_copy(root.path(), &id, "server timeout").unwrap());
        for dir in ["sessions/2026/11/01", "archived_sessions"] {
            let folder = root.path().join(dir);
            fs::create_dir_all(&folder).unwrap();
            let path = folder.join(format!("rollout-date-{id}.jsonl"));
            fs::write(&path, "").unwrap();
            assert!(!missing_copy(root.path(), &id, &error).unwrap());
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    #[ignore = "requires an isolated local Codex rollout created by a mock provider"]
    fn export_once_and_keep_source_resumable() {
        let dir = managed_home().unwrap();
        let path = PathBuf::from(std::env::var_os("DOLINA_EXPORT_FIXTURE").unwrap());
        assert!(
            dir.starts_with(std::env::temp_dir().canonicalize().unwrap())
                || dir.starts_with("/private/tmp")
        );
        assert!(native_home().starts_with(dir.parent().unwrap()));
        let stem = path.file_stem().unwrap().to_str().unwrap();
        let id = &stem[stem.len() - 36..];
        let reference = NativeResume::Provider {
            id: id.into(),
            path: Some(path.clone()),
        };
        assert!(is_managed(&reference));
        let binary = CODEX.locate().unwrap();
        let before = fs::read(&path).unwrap();
        let first = show_in_codex(&binary, &reference, "Dolina test").unwrap();
        assert_ne!(id, first);
        assert_eq!(
            first,
            show_in_codex(&binary, &reference, "Dolina test").unwrap()
        );
        let mut probe = Probe::open(&binary).unwrap();
        let threads = probe.call("thread/list", json!({})).unwrap();
        assert_eq!(threads["data"].as_array().unwrap().len(), 1, "{threads}");
        assert_eq!(threads["data"][0]["id"], first);
        let copy = probe
            .call("thread/read", json!({"threadId":first,"includeTurns":true}))
            .unwrap();
        assert_eq!(copy["thread"]["turns"].as_array().unwrap().len(), 2);
        assert_eq!(CODEX.load_history(&reference).unwrap()["id"], id);
        let exported_path = PathBuf::from(copy["thread"]["path"].as_str().unwrap());
        assert!(
            exported_path
                .canonicalize()
                .unwrap()
                .starts_with(native_home().canonicalize().unwrap())
        );
        fs::remove_file(exported_path).unwrap();
        let replacement = show_in_codex(&binary, &reference, "Dolina test").unwrap();
        assert_ne!(first, replacement);
        assert_eq!(
            replacement,
            show_in_codex(&binary, &reference, "Dolina test").unwrap()
        );
        assert_eq!(before, fs::read(&path).unwrap());
    }
}
