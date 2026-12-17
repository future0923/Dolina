//! Only enrich the existing submission on the wire. Native commands and
//! running-turn steers must retain their exact arguments.
use serde_json::{Value, json};

pub const REFERENCE_HEADER: &str = "【Dolina · 参考上下文】\n";

fn command(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .and_then(|t| t.strip_prefix('/'))
        .is_some_and(|word| !word.contains('/'))
}

pub(super) fn append(frame: &mut Value, note: &str) -> bool {
    if note.is_empty() {
        return false;
    }
    let note = format!("{REFERENCE_HEADER}{note}");
    if frame["type"] == "prompt" && frame["streamingBehavior"].is_null() {
        let Some(text) = frame["message"].as_str() else {
            return false;
        };
        if command(text) {
            return false;
        }
        frame["message"] = json!(format!("{text}\n\n{note}"));
        return true;
    }
    let (blocks, extra) = if frame["method"] == "turn/start" {
        (
            frame.pointer_mut("/params/input"),
            json!({"type":"text","text":note,"text_elements":[]}),
        )
    } else if frame["method"] == "session/prompt" {
        (
            frame.pointer_mut("/params/prompt"),
            json!({"type":"text","text":note,"_meta":{"dolina/note":true}}),
        )
    } else if frame["type"] == "user" && frame["message"]["role"] == "user" {
        let content = &mut frame["message"]["content"];
        if let Some(text) = content.as_str() {
            if command(text) {
                return false;
            }
            *content = json!([{"type":"text","text":text}]);
        }
        (Some(content), json!({"type":"text","text":note}))
    } else {
        return false;
    };
    let Some(blocks) = blocks.and_then(Value::as_array_mut) else {
        return false;
    };
    if blocks
        .iter()
        .any(|b| b["text"].as_str().is_some_and(command))
    {
        return false;
    }
    blocks.push(extra);
    true
}

#[test]
fn context_only_changes_real_prompts() {
    for mut frame in [
        json!({"type":"prompt","message":"/tmp/a.txt go"}),
        json!({"type":"user","message":{"role":"user","content":"go"}}),
        json!({"method":"session/prompt","params":{"prompt":[{"type":"text","text":"go"}]}}),
        json!({"method":"turn/start","params":{"input":[{"type":"text","text":"go"}]}}),
    ] {
        assert!(append(&mut frame, "history"));
        assert_eq!(frame.to_string().matches("history").count(), 1);
        assert!(frame.to_string().contains("go"));
    }
    for mut frame in [
        json!({"type":"prompt","message":"/compact"}),
        json!({"type":"prompt","message":"go","streamingBehavior":"steer"}),
        json!({"method":"turn/interrupt"}),
        json!({"method":"turn/start"}),
    ] {
        let before = frame.clone();
        assert!(!append(&mut frame, "history"));
        assert_eq!(before, frame);
    }
}
