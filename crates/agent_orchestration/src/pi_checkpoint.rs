//! Evidence for one Pi native session in a directory owned exclusively by
//! the host. Keep writers stopped through validation and native resume.
//! Pi's adapter reopens by name, so hashing cannot replace that exclusion.

use crate::{Error, Result};
use agent_core::{AgentAdapter, NativeResume};
use agent_pi::{AgentMessage, ContentBlock, MessageContent, PI};
use rustix::fs::{Mode, OFlags, open, openat};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, Metadata},
    io::Read,
    os::unix::fs::MetadataExt,
    path::Path,
};

const MAX_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn fingerprint(reference: &NativeResume, sessions: &Path) -> Result<[u8; 32]> {
    Ok(fingerprint_with_length(reference, sessions)?.0)
}

/// Capture both values from the same descriptor and the same read. The
/// boundary must not come from a later path lookup while the engine is live.
pub(crate) fn fingerprint_with_length(
    reference: &NativeResume,
    sessions: &Path,
) -> Result<([u8; 32], u64)> {
    with_history(reference, sessions, |path, id, data| {
        Ok((digest(path, id, data), data.len() as u64))
    })
}

fn digest(path: &Path, id: &str, data: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"peregrine/pi-checkpoint/v1");
    for field in [path.as_os_str().as_encoded_bytes(), id.as_bytes(), data] {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field);
    }
    digest.finalize().into()
}

/// Return evidence of a user submission, not of an assistant response.
/// The caller still compares the exact returned text to the pending report.
pub(crate) fn receipt_text(
    reference: &NativeResume,
    sessions: &Path,
    prior: [u8; 32],
    prior_len: u64,
) -> Result<String> {
    with_history(reference, sessions, |path, id, data| {
        if prior_len == 0 || prior_len >= data.len() as u64 {
            return Err(Error::Conflict);
        }
        // Check the single saved boundary, never hash each possible prefix.
        let (prefix, added) = data.split_at(prior_len as usize);
        if !prefix.ends_with(b"\n") || digest(path, id, prefix) != prior {
            return Err(Error::Conflict);
        }
        appended_user(reference, prefix, added)
    })
}

fn appended_user(reference: &NativeResume, prefix: &[u8], added: &[u8]) -> Result<String> {
    // The whole file was validated, including its last newline. Each added
    // record must directly extend the previous leaf. Reject a fork even if
    // it happens to contain the very same text as a legitimate submission.
    let newline = |b: &u8| *b == b'\n';
    let parse = |line: &[u8]| serde_json::from_slice::<Entry>(line).map_err(|_| Error::Conflict);
    let previous = parse(
        prefix
            .split_inclusive(newline)
            .next_back()
            .ok_or(Error::Conflict)?,
    )?;
    let mut suffix = added.split_inclusive(newline);
    let first = suffix.next().ok_or(Error::Conflict)?;
    let user = parse(first)?;
    if previous.kind == "session"
        || user.kind != "message"
        || user.parent.as_ref() != Some(&previous.id)
        || !user.message.is_some_and(|m| m.role == "user")
    {
        return Err(Error::Conflict);
    }
    let mut tip = user.id;
    for line in suffix {
        let row = parse(line)?;
        if row.parent.as_ref() != Some(&tip) || row.message.is_some_and(|m| m.role == "user") {
            return Err(Error::Conflict);
        }
        tip = row.id;
    }

    let history = PI.load_history(reference).map_err(|_| Error::Conflict)?;
    let last_user = history["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .rev()
                .find(|message| message["role"] == "user")
        })
        .ok_or(Error::Conflict)?;
    let row: serde_json::Value = serde_json::from_slice(first).map_err(|_| Error::Conflict)?;
    if last_user != &row["message"] {
        return Err(Error::Conflict);
    }

    // Decode the original JSONL using Pi's own wire types. Do not flatten
    // mixed media or silently skip missing/ambiguous text blocks.
    #[derive(Deserialize)]
    struct UserRow {
        message: AgentMessage,
    }
    let row: UserRow = serde_json::from_slice(first).map_err(|_| Error::Conflict)?;
    let text = match row.message.content {
        MessageContent::Text(text) => text,
        MessageContent::Blocks(mut blocks) if blocks.len() == 1 => match blocks.pop() {
            Some(ContentBlock::Text { text }) => text,
            _ => return Err(Error::Conflict),
        },
        _ => return Err(Error::Conflict),
    };
    if text.trim().is_empty() {
        return Err(Error::Conflict);
    }
    Ok(text)
}

fn with_history<T>(
    reference: &NativeResume,
    sessions: &Path,
    inspect: impl FnOnce(&Path, &str, &[u8]) -> Result<T>,
) -> Result<T> {
    let NativeResume::Provider {
        id,
        path: Some(path),
    } = reference
    else {
        return Err(Error::Conflict);
    };
    let name = path.file_name().ok_or(Error::Conflict)?;
    let root = sessions.canonicalize().map_err(|_| Error::Conflict)?;
    if !valid_id(id)
        || sessions.as_os_str() != root.as_os_str()
        || path.as_os_str() != root.join(name).as_os_str()
        || path
            .canonicalize()
            .map_err(|_| Error::Conflict)?
            .as_os_str()
            != path.as_os_str()
    {
        return Err(Error::Conflict);
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let directory =
        open(&root, flags | OFlags::DIRECTORY, Mode::empty()).map_err(|_| Error::Conflict)?;
    let before = fs::symlink_metadata(path).map_err(|_| Error::Conflict)?;
    if !before.is_file() || before.nlink() != 1 || before.len() > MAX_BYTES {
        return Err(Error::Conflict);
    }
    let file = File::from(
        openat(&directory, name, flags | OFlags::NOCTTY, Mode::empty())
            .map_err(|_| Error::Conflict)?,
    );
    let unchanged = |metadata: std::io::Result<Metadata>| {
        metadata.is_ok_and(|m| {
            m.is_file()
                && m.dev() == before.dev()
                && m.ino() == before.ino()
                && m.nlink() == 1
                && m.len() == before.len()
                && m.mtime() == before.mtime()
                && m.mtime_nsec() == before.mtime_nsec()
                && m.ctime() == before.ctime()
                && m.ctime_nsec() == before.ctime_nsec()
        })
    };
    if !unchanged(file.metadata()) {
        return Err(Error::Conflict);
    }
    let mut data = Vec::new();
    (&file)
        .take(before.len() + 1)
        .read_to_end(&mut data)
        .map_err(|_| Error::Conflict)?;
    if data.len() as u64 != before.len()
        || !valid_history(&data, id)
        || !unchanged(fs::symlink_metadata(path))
        || PI.resume_argument(reference).map_err(|_| Error::Conflict)?
            != path.to_str().ok_or(Error::Conflict)?
    {
        return Err(Error::Conflict);
    }
    let evidence = inspect(path, id, &data)?;
    if !unchanged(file.metadata()) || !unchanged(fs::symlink_metadata(path)) {
        return Err(Error::Conflict);
    }
    Ok(evidence)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control)
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(rename = "parentId")]
    parent: Option<String>,
    message: Option<Message>,
}
#[derive(Deserialize)]
struct Message {
    role: String,
}

// The history viewer can skip damaged rows. A resumable checkpoint cannot.
// Check only the native envelope, leaving message content to the Pi adapter.
fn valid_history(data: &[u8], session_id: &str) -> bool {
    let Ok(text) = std::str::from_utf8(data) else {
        return false;
    };
    let Some(rows) = text.strip_suffix('\n') else {
        return false;
    };
    let mut seen = HashSet::new();
    let mut has_message = false;
    for (index, line) in rows.split('\n').enumerate() {
        let Ok(row) = serde_json::from_str::<Entry>(line) else {
            return false;
        };
        if index == 0 {
            if row.kind != "session"
                || row.id != session_id
                || row.parent.is_some()
                || row.message.is_some()
            {
                return false;
            }
        } else {
            if row.kind == "session"
                || row.kind.trim().is_empty()
                || !valid_id(&row.id)
                || row.parent.is_some_and(|parent| !seen.contains(&parent))
                || !seen.insert(row.id)
            {
                return false;
            }
            if row.kind == "message" {
                if !row
                    .message
                    .is_some_and(|message| !message.role.trim().is_empty())
                {
                    return false;
                }
                has_message = true;
            }
        }
    }
    has_message
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const SESSION: &str = concat!(
        "{\"type\":\"session\",\"id\":\"one\",\"version\":3}\n",
        "{\"type\":\"message\",\"id\":\"a\",\"parentId\":null,\"message\":{\"role\":\"user\",\"content\":\"ask\"}}\n",
        "{\"type\":\"message\",\"id\":\"b\",\"parentId\":\"a\",\"message\":{\"role\":\"assistant\",\"content\":\"answer\"}}\n"
    );

    fn provider(path: &Path, id: &str) -> NativeResume {
        NativeResume::Provider {
            id: id.into(),
            path: Some(path.into()),
        }
    }

    const ADDED: &str = concat!(
        r#"{"type":"message","id":"c","parentId":"b","message":{"role":"user","content":[{"type":"text","text":"  评审\n完成  "}]}}"#,
        "\n"
    );
    const REPLY: &str = concat!(
        r#"{"type":"message","id":"d","parentId":"c","message":{"role":"assistant","content":"ask"}}"#,
        "\n"
    );
    const LEN: u64 = SESSION.len() as u64;

    #[test]
    fn accepts_one_exact_appended_user_with_or_without_a_later_answer() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("chat.jsonl");
        let reference = provider(&path, "one");
        fs::write(&path, SESSION).unwrap();
        let prior = fingerprint(&reference, &root).unwrap();
        for reply in ["", REPLY] {
            fs::write(&path, format!("{SESSION}{ADDED}{reply}")).unwrap();
            assert_eq!(
                receipt_text(&reference, &root, prior, LEN).unwrap(),
                "  评审\n完成  "
            );
        }
        // A matching old string alone would not suffice. This one has a
        // distinct new row directly after the checkpoint.
        let added = REPLY
            .replace("assistant", "user")
            .replace(r#""parentId":"c""#, r#""parentId":"b""#);
        fs::write(&path, format!("{SESSION}{added}")).unwrap();
        assert_eq!(receipt_text(&reference, &root, prior, LEN).unwrap(), "ask");
    }

    #[test]
    fn requires_original_prefix_boundary_file_name_and_session_id() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("chat.jsonl");
        let reference = provider(&path, "one");
        fs::write(&path, SESSION).unwrap();
        let prior = fingerprint(&reference, &root).unwrap();
        let current = format!("{SESSION}{ADDED}");
        fs::write(&path, &current).unwrap();
        for bad in [0, LEN - 1, LEN + 1, current.len() as u64, u64::MAX] {
            assert!(receipt_text(&reference, &root, prior, bad).is_err());
        }
        let cut = &SESSION.as_bytes()[..SESSION.len() - 1];
        assert!(receipt_text(&reference, &root, digest(&path, "one", cut), LEN - 1).is_err());
        let copy = root.join("copy.jsonl");
        fs::copy(&path, &copy).unwrap();
        assert!(receipt_text(&provider(&copy, "one"), &root, prior, LEN).is_err());
        fs::write(&path, current.replace("one", "two")).unwrap();
        assert!(receipt_text(&provider(&path, "two"), &root, prior, LEN).is_err());
        fs::write(&path, current.replace("answer", "edited")).unwrap();
        assert!(receipt_text(&reference, &root, prior, LEN).is_err());
    }

    #[test]
    fn rejects_old_messages_forks_ambiguous_roles_and_partial_content() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("chat.jsonl");
        let reference = provider(&path, "one");
        fs::write(&path, SESSION).unwrap();
        let prior = fingerprint(&reference, &root).unwrap();
        let block = r#"[{"type":"text","text":"  评审\n完成  "}]"#;
        let fork = REPLY.replace(r#""parentId":"c""#, r#""parentId":"b""#);
        for suffix in [
            String::new(),
            fork.clone(),
            ADDED.replace("user", "assistant"),
            ADDED.replace(r#""role":"user""#, r#""role":"assistant","role":"user""#),
            ADDED.replace(r#""parentId":"b""#, r#""parentId":"a""#),
            ADDED.replace(r#""parentId":"b""#, r#""parentId":null"#),
            format!("{ADDED}{fork}"),
            format!("{ADDED}{}", REPLY.replace("assistant", "user")),
            ADDED.trim_end().to_owned(),
            format!("{ADDED}{{"),
            ADDED.replace(block, "null"),
            ADDED.replace(block, "[]"),
            ADDED.replace(block, r#"" ""#),
            ADDED.replace(block, r#"[{"type":"image","mimeType":"image/png"}]"#),
            ADDED.replace(
                block,
                r#"[{"type":"text","text":"A"},{"type":"text","text":"B"}]"#,
            ),
        ] {
            fs::write(&path, format!("{SESSION}{suffix}")).unwrap();
            assert!(
                receipt_text(&reference, &root, prior, LEN).is_err(),
                "unexpected receipt for {suffix}"
            );
        }
    }

    #[test]
    fn binds_exact_bytes_path_and_provider_id() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("chat.jsonl");
        let original = provider(&path, "one");
        fs::write(&path, SESSION).unwrap();
        let digest = fingerprint(&original, &root).unwrap();
        assert_eq!(digest, fingerprint(&original, &root).unwrap());
        let peer = root.join("copy.jsonl");
        fs::copy(&path, &peer).unwrap();
        assert_ne!(digest, fingerprint(&provider(&peer, "one"), &root).unwrap());
        assert!(fingerprint(&provider(&path, "two"), &root).is_err());
        assert!(fingerprint(&NativeResume::File { path: path.clone() }, &root).is_err());
        assert!(
            fingerprint(
                &NativeResume::Provider {
                    id: "one".into(),
                    path: None
                },
                &root
            )
            .is_err()
        );
        fs::write(&path, SESSION.replace("answer", "edit!!")).unwrap();
        assert_ne!(digest, fingerprint(&original, &root).unwrap());
        fs::write(&path, SESSION.replace("one", "two")).unwrap();
        assert!(fingerprint(&original, &root).is_err());
        assert_ne!(digest, fingerprint(&provider(&path, "two"), &root).unwrap());
        fs::write(&path, SESSION.replace("one", " ")).unwrap();
        assert!(fingerprint(&provider(&path, " "), &root).is_err());
    }

    #[test]
    fn rejects_aliases_links_and_paths_outside_the_direct_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("chat.jsonl");
        fs::write(&path, SESSION).unwrap();
        let bad = |path: &Path, directory: &Path| {
            assert!(fingerprint(&provider(path, "one"), directory).is_err())
        };
        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        let child = sub.join("inner.jsonl");
        fs::copy(&path, &child).unwrap();
        bad(&child, &root);
        bad(&path, &sub);
        bad(&sub, &root);
        bad(&sub.join("../chat.jsonl"), &root);
        let alias = root.join("alias");
        symlink(&sub, &alias).unwrap();
        bad(&alias.join("inner.jsonl"), &alias);
        let link = root.join("link.jsonl");
        symlink(&path, &link).unwrap();
        bad(&link, &root);
        let hard = root.join("hard.jsonl");
        fs::hard_link(&path, &hard).unwrap();
        bad(&path, &root);
        bad(&hard, &root);
    }

    #[test]
    fn rejects_damaged_headers_truncated_or_invalid_rows_and_oversize_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("chat.jsonl");
        let reference = provider(&path, "one");
        for invalid in [
            String::new(),
            SESSION.split_inclusive('\n').next().unwrap().to_owned(),
            SESSION.replace("session", "other"),
            SESSION.replace("\"id\":\"one\"", "\"id\":\"bad\",\"id\":\"one\""),
            SESSION.trim_end().into(),
            format!("{SESSION}{{"),
            format!("{SESSION}{{\n"),
            format!("{SESSION}{SESSION}"),
            SESSION.replace("\"parentId\":\"a\"", "\"parentId\":\"z\""),
            SESSION.replace("\"id\":\"b\"", "\"id\":\"a\""),
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(fingerprint(&reference, &root).is_err());
        }
        let mut invalid = SESSION.as_bytes().to_vec();
        invalid[SESSION.find("answer").unwrap()] = 0xff;
        fs::write(&path, invalid).unwrap();
        assert!(fingerprint(&reference, &root).is_err());
        File::create(&path).unwrap().set_len(MAX_BYTES + 1).unwrap();
        assert!(fingerprint(&reference, &root).is_err());
    }
}
