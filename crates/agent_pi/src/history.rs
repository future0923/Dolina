//! Read and verify Pi's native JSONL without launching it.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use agent_core::{ForkPrompt, NativeResume};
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

pub fn fork_before(reference: &NativeResume, prompts: &[String], destination: &Path, id: &str, timestamp: &str) -> io::Result<()> {
    if prompts.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidData,"没有选中的 Pi 消息")); }
    fork(reference, prompts.iter().map(|s| (s.as_str(), None)), destination, id, timestamp, None)
}

/// A new conversation has no local stage log to identify inherited recaps.
/// Validate the exact native branch first, then omit only those recaps in the copy.
pub fn fork_conversation(reference: &NativeResume, prompts: &[ForkPrompt], destination: &Path, id: &str, timestamp: &str) -> io::Result<()> {
    let prompts = prompts.iter().map(|p| match &p.native {
        Some(wire) => (wire.as_str(), Some(p.text.as_str())),
        None => (p.text.as_str(), None),
    });
    fork(reference, prompts, destination, id, timestamp, None)
}

/// Continue the entire active branch in a fresh directory. Never append to
/// the transcript attached to an earlier parent turn.
pub fn fork_member(reference:&NativeResume,destination:&Path,id:&str,timestamp:&str,cwd:&Path)->io::Result<()> {
    fork(reference, std::iter::empty(), destination, id, timestamp, Some(cwd))
}

fn fork<'a>(reference: &NativeResume, prompts: impl Iterator<Item = (&'a str, Option<&'a str>)>,
    destination: &Path, id: &str, timestamp: &str, cwd: Option<&Path>) -> io::Result<()> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    open(reference)?;
    let source = reference.path().ok_or_else(|| invalid("缺少 Pi 原生会话路径"))?;
    let mut reader = BufReader::new(File::open(source)?);
    let mut header_line = String::new();
    reader.read_line(&mut header_line)?;
    let mut header: Value = serde_json::from_str(&header_line)?;
    if header["type"] != "session" || matches!(reference, NativeResume::Provider { id, .. } if header["id"] != id.as_str()) {
        return Err(invalid("Pi 原生会话已变化"));
    }
    let mut entries = HashMap::new();
    let mut leaf = None;
    for line in reader.lines() {
        let line = line?;
        let entry: Value = serde_json::from_str(&line)?;
        let Some(entry_id) = entry["id"].as_str().map(str::to_owned) else { return Err(invalid("Pi 会话包含无 ID 的记录")); };
        leaf = Some(entry_id.clone());
        if entries.insert(entry_id, entry).is_some() { return Err(invalid("Pi 会话记录 ID 重复")); }
    }
    let mut branch = Vec::new();
    while let Some(entry_id) = leaf {
        let entry = entries.remove(&entry_id).ok_or_else(|| invalid("Pi 会话的活动分支不完整"))?;
        leaf = entry["parentId"].as_str().map(str::to_owned);
        branch.push(entry);
    }
    branch.reverse();
    let cutoff=if let Some(cwd)=cwd {
        if !branch.iter().any(|entry| entry["message"]["role"]=="assistant"){return Err(invalid("原成员会话尚未保存"));}
        header["cwd"]=json!(cwd);
        branch.len()
    }else{
        let mut users = branch.iter_mut().enumerate()
            .filter(|(_, entry)| entry["type"] == "message" && entry["message"]["role"] == "user");
        let mut cutoff = None;
        for (expected, original) in prompts {
            let (index, entry) = users.next().ok_or_else(|| invalid("Pi 尚未保存这条消息"))?;
            let content = &mut entry["message"]["content"];
            let text = content.as_str().map(str::to_owned).unwrap_or_else(|| {
                content.as_array().into_iter().flatten().filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n")
            });
            if text != expected { return Err(invalid("Pi 的活动分支和窗口记录不一致，未创建副本")); }
            if let Some(original) = original {
                let suffix = expected.strip_prefix(original)
                    .filter(|s| s.strip_prefix("\n\n").is_some_and(|n| n.starts_with(agent_core::REFERENCE_HEADER)))
                    .ok_or_else(|| invalid("无法核对 Pi 原始消息"))?;
                let block = if let Some(blocks) = content.as_array_mut() {
                    &mut blocks.iter_mut().rev().find(|b| b["type"] == "text")
                        .ok_or_else(|| invalid("缺少 Pi 消息正文"))?["text"]
                } else { content };
                let body = block.as_str().and_then(|t| t.strip_suffix(suffix))
                    .ok_or_else(|| invalid("无法核对 Pi 消息正文"))?;
                *block = json!(body);
            }
            cutoff = Some(index);
        }
        cutoff.ok_or_else(|| invalid("没有选中的 Pi 消息"))?
    };
    header["id"] = json!(id);
    header["timestamp"] = json!(timestamp);
    header["parentSession"] = json!(source);
    let parent = destination.parent().ok_or_else(|| invalid("副本路径无效"))?;
    fs::create_dir_all(parent)?;
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(destination)?;
    let result = (|| {
        let mut output = BufWriter::new(file);
        for entry in std::iter::once(&header).chain(&branch[..cutoff]) {
            serde_json::to_writer(&mut output, entry)?;
            output.write_all(b"\n")?;
        }
        output.flush()
    })();
    if result.is_err() { fs::remove_file(destination).ok(); }
    result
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

    #[test]
    fn new_branch_checks_native_text_but_inherits_only_user_input_and_images() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let native = format!("hello\n\n{}summary", agent_core::REFERENCE_HEADER);
        let image = json!({"type":"image","data":"AA==","mimeType":"image/png"});
        let source = [
            json!({"type":"session","id":"source"}),
            json!({"type":"message","id":"a","message":{"role":"user","content":[
                {"type":"text","text":native},image]}}),
            json!({"type":"message","id":"b","parentId":"a","message":{"role":"user","content":native}}),
        ].map(|entry| entry.to_string()).join("\n");
        fs::write(&path, &source).unwrap();
        let reference = NativeResume::Provider { id: "source".into(), path: Some(path.clone()) };
        let prompts = [(); 2].map(|_| ForkPrompt { text: "hello".into(), native: Some(native.clone()) });
        let output = dir.path().join("copy.jsonl");
        fork_conversation(&reference, &prompts, &output, "copy", "").unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), source);
        let copy = load(&NativeResume::Provider { id: "copy".into(), path: Some(output) }).unwrap();
        assert_eq!(copy["messages"], json!([{"role":"user","content":[{"type":"text","text":"hello"},image]}]));
    }

    #[test]
    fn fork_copies_only_ancestors_before_the_selected_turn() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let file = concat!(
            "{\"type\":\"session\",\"id\":\"original\",\"version\":3}\n",
            "{\"type\":\"message\",\"id\":\"one\",\"parentId\":null,\"message\":{\"role\":\"user\",\"content\":\"repeat\"}}\n",
            "{\"type\":\"message\",\"id\":\"unused\",\"parentId\":\"one\",\"message\":{\"role\":\"assistant\",\"content\":\"discard me\"}}\n",
            "{\"type\":\"message\",\"id\":\"reply\",\"parentId\":\"one\",\"message\":{\"role\":\"assistant\",\"content\":\"keep me\"}}\n",
            "{\"type\":\"message\",\"id\":\"two\",\"parentId\":\"reply\",\"message\":{\"role\":\"user\",\"content\":\"repeat\"}}\n"
        );
        fs::write(&source, file).unwrap();
        let reference = NativeResume::Provider { id: "original".into(), path: Some(source.clone()) };
        let output = dir.path().join("fork.jsonl");
        fork_before(&reference, &["repeat".into(), "repeat".into()], &output, "copy", "2026-01-01T00:00:00Z").unwrap();
        let history = load(&NativeResume::Provider { id: "copy".into(), path: Some(output) }).unwrap();
        assert_eq!(history["messages"].as_array().unwrap().len(), 2);
        assert_eq!(history["messages"][1]["content"], "keep me");
        assert_eq!(fs::read_to_string(&source).unwrap(), file);
        let continued = dir.path().join("continued.jsonl");
        let cwd = dir.path().join("new-source");
        fork_member(&reference, &continued, "member", "2026-01-01T00:00:00Z", &cwd).unwrap();
        let transcript = fs::read_to_string(&continued).unwrap();
        let header: Value = serde_json::from_str(transcript.lines().next().unwrap()).unwrap();
        assert_eq!(header["cwd"], cwd.to_str().unwrap());
        assert_eq!(header["id"], "member");
        assert_eq!(transcript.lines().count(), 4);
        assert!(transcript.contains("keep me") && !transcript.contains("discard me"));
        assert_eq!(fs::read_to_string(&source).unwrap(), file);
        let invalid = dir.path().join("invalid.jsonl");
        assert!(fork_before(&reference, &["repeat".into(), "different".into()], &invalid, "bad", "").is_err());
        assert!(!invalid.exists());
    }
}
