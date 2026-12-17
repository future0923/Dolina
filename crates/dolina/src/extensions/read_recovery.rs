//! ReadMcp only. Buttons, jobs and model calls never enter the retry loop.
use dolina_gpui::read_recovery::{ReadBackoff, ReadFailure};
use serde_json::Value;

pub(super) fn decode(result: Value) -> Result<Value, ReadFailure> {
    if result["isError"] == true {
        // Never surface tool output, driver errors, addresses or credentials.
        return Err(match result["_meta"]["dolina/readError"].as_str() {
            Some("network") => ReadFailure::Network,
            Some("team_database") => ReadFailure::Database,
            Some("busy") => ReadFailure::Busy,
            _ => "MCP 没有返回有效的只读结果".into(),
        });
    }
    if let Some(value) = result.get("structuredContent").filter(|v| v.is_object()) {
        return Ok(value.clone());
    }
    if let Some(content) = result.get("content") {
        let text = content
            .as_array()
            .filter(|items| items.len() == 1)
            .and_then(|items| items.first())
            .filter(|item| item["type"] == "text")
            .and_then(|item| item["text"].as_str())
            .ok_or("MCP 没有返回 JSON 数据")?;
        return serde_json::from_str(text).map_err(|_| "MCP 返回的 JSON 无效".into());
    }
    Ok(result)
}

// Background one-shot consumers have no page lifetime. Bound their total
// backoff to three seconds. Each attempt re-enters the broker's live checks.
pub(crate) fn bounded<T>(read: impl FnMut() -> Result<T, ReadFailure>) -> super::Result<T> {
    retry(read, std::thread::sleep)
}

fn retry<T>(
    mut read: impl FnMut() -> Result<T, ReadFailure>,
    mut wait: impl FnMut(std::time::Duration),
) -> super::Result<T> {
    let mut policy = ReadBackoff::default();
    let mut retries = 2;
    loop {
        match read() {
            Ok(data) => return Ok(data),
            Err(error) => match policy.next_delay(&error) {
                Some(delay) if retries > 0 => {
                    retries -= 1;
                    wait(delay);
                }
                _ => return Err(error.message().into()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retry_only_recognized_read_errors_without_leaking_details() {
        let outage = json!({"isError":true,"_meta":{"dolina/readError":"team_database"},
            "content":[{"type":"text","text":"secret"}]});
        let mut delays = vec![];
        let mut replies = [
            outage.clone(),
            outage.clone(),
            json!({"content":[{"type":"text","text":"[]"}]}),
        ]
        .into_iter();
        assert_eq!(
            retry(
                || decode(replies.next().unwrap()),
                |d| delays.push(d.as_secs())
            )
            .unwrap(),
            json!([])
        );
        assert_eq!(delays, [1, 2]);
        let mut attempts = 0;
        assert_eq!(
            retry(
                || {
                    attempts += 1;
                    decode(outage.clone())
                },
                |_| {}
            )
            .unwrap_err(),
            "暂时无法连接团队数据库"
        );
        assert_eq!(attempts, 3);
        for name in ["unknown", "auth", "TLS", "EHOSTUNREACH"] {
            let reply = json!({"isError":true,"_meta":{"dolina/readError":name},"content":[{"text":"secret"}]});
            let error =
                retry(|| decode(reply.clone()), |_| panic!("unexpected retry")).unwrap_err();
            assert!(!error.contains("secret"));
        }
        let success =
            json!({"_meta":{"dolina/readError":"network"},"structuredContent":{"ok":true}});
        assert_eq!(decode(success).unwrap(), json!({"ok":true}));
    }
}
