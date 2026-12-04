//! Read and verify Pi's native JSONL without launching it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};

use agent_core::NativeResume;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    #[serde(rename = "parentId")]
    parent: Option<String>,
    message: Option<Value>,
}

fn open(reference: &NativeResume) -> io::Result<BufReader<File>> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let path = reference
        .path()
        .ok_or_else(|| invalid("缺少 Pi 原生会话文件路径"))?;
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("Pi 原生会话不是普通文件"));
    }
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let header: Entry = serde_json::from_str(&line).map_err(|_| invalid("Pi 会话文件头无效"))?;
    if header.kind != "session" {
        return Err(invalid("Pi 会话文件头无效"));
    }
    if let NativeResume::Provider { id, .. } = reference
        && header.id.as_ref() != Some(id)
    {
        return Err(invalid("Pi 原生会话 ID 与索引不匹配"));
    }
    Ok(reader)
}

pub(crate) fn resume_argument(reference: &NativeResume) -> io::Result<String> {
    open(reference)?;
    reference
        .path()
        .and_then(|path| path.to_str())
        .map(str::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Pi 会话路径不是 UTF-8"))
}

/// Messages on the active branch, oldest first, excluding system messages.
pub(crate) fn load(reference: &NativeResume) -> io::Result<Value> {
    let mut parents = HashMap::new();
    let mut messages = HashMap::new();
    let mut leaf = None;
    for line in open(reference)?.lines() {
        let line = line?;
        let Ok(entry) = serde_json::from_str::<Entry>(&line) else {
            continue;
        };
        let Some(id) = entry.id else { continue };
        if entry.kind == "message"
            && let Some(message) = entry.message.filter(Value::is_object)
            && message["role"] != "system"
        {
            messages.insert(id.clone(), message);
        }
        parents.insert(id.clone(), entry.parent);
        leaf = Some(id);
    }
    let mut branch = Vec::new();
    while let Some(id) = leaf {
        if let Some(message) = messages.remove(&id) {
            branch.push(message);
        }
        leaf = parents.remove(&id).flatten();
    }
    branch.reverse();
    Ok(json!({ "messages": branch }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_native_file_replaced_by_a_different_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let original = NativeResume::Provider {
            id: "original".into(),
            path: Some(path.clone()),
        };
        assert_eq!(
            resume_argument(&original).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        std::fs::write(&path, b"{\"type\":\"session\",\"id\":\"replacement\"}\n").unwrap();
        assert_eq!(
            load(&original).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            resume_argument(&original).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
