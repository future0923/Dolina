use super::{Duration, FRAME_LIMIT, HANDSHAKE_TIME, Result, ToolCatalog, Value};
use crate::extensions::oauth::Binding;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use std::sync::{Arc, LazyLock, Mutex};

// Dropping a pooled session aborts both a pending GET and a silent, open body read.
static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("MCP notification runtime")
});

pub(super) struct PushStream(tokio::task::JoinHandle<()>);

impl Drop for PushStream {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Default)]
pub(super) struct SseEvent {
    data: String,
    id: Option<String>,
}

impl SseEvent {
    pub(super) fn line(
        &mut self,
        line: &str,
        last_id: &mut Option<String>,
    ) -> Result<Option<Value>> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if let Some(id) = self.id.take() {
                *last_id = (!id.is_empty()).then_some(id);
            }
            let data = std::mem::take(&mut self.data);
            return Ok(serde_json::from_str(&data).ok());
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "id" if !value.contains('\0') => self.id = Some(value.to_owned()),
            "data" => {
                if self.data.len() + value.len() + 1 > FRAME_LIMIT as usize {
                    return Err("MCP 事件太大".into());
                }
                self.data.push_str(value);
                self.data.push('\n');
            }
            _ => {}
        }
        Ok(None)
    }
}

impl PushStream {
    pub(super) fn start(
        url: &str,
        session: Option<&str>,
        protocol: Option<&str>,
        oauth: Option<Binding>,
        mut headers: HeaderMap,
        catalog: Arc<Mutex<ToolCatalog>>,
    ) -> Option<Self> {
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        for (key, value) in [
            ("mcp-session-id", session),
            ("mcp-protocol-version", protocol),
        ] {
            if let Some(value) = value {
                headers.insert(key, HeaderValue::from_str(value).ok()?);
            }
        }
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(HANDSHAKE_TIME)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()?;
        let url = url.to_owned();
        Some(Self(RUNTIME.spawn(async move {
            let mut delay = 1;
            let mut last_id = None;
            loop {
                let mut request = client.get(&url);
                if let Some(id) = &last_id {
                    request = request.header("last-event-id", id);
                }
                let bearer = if let Some(binding) = oauth.clone() {
                    match tokio::task::spawn_blocking(move || binding.header()).await {
                        Ok(Ok(token)) => token,
                        _ => return,
                    }
                } else {
                    None
                };
                if let Some(token) = &bearer {
                    let Ok(mut header) = HeaderValue::from_str(token) else {
                        return;
                    };
                    header.set_sensitive(true);
                    request = request.header(AUTHORIZATION, header);
                }
                if let Ok(Ok(reply)) = tokio::time::timeout(HANDSHAKE_TIME, request.send()).await {
                    if reply.status() == reqwest::StatusCode::UNAUTHORIZED {
                        if let (Some(binding), Some(token)) = (&oauth, bearer) {
                            binding.invalidate(&token);
                        }
                        return;
                    }
                    if matches!(
                        reply.status(),
                        reqwest::StatusCode::METHOD_NOT_ALLOWED | reqwest::StatusCode::NOT_FOUND
                    ) {
                        return;
                    }
                    if reply.status().is_success()
                        && reply
                            .headers()
                            .get(CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .is_some_and(|v| {
                                v.split(';').next().is_some_and(|t| {
                                    t.trim().eq_ignore_ascii_case("text/event-stream")
                                })
                            })
                    {
                        {
                            let mut catalog = catalog.lock().unwrap();
                            // A list fetched before this stream opened may have missed a change.
                            catalog.invalidate();
                            catalog.notifications = true;
                        }
                        let start = std::time::Instant::now();
                        let _ = consume(reply, &catalog, &mut last_id).await;
                        {
                            let mut catalog = catalog.lock().unwrap();
                            catalog.notifications = false;
                            catalog.invalidate();
                        }
                        if start.elapsed() >= Duration::from_secs(30) {
                            delay = 1;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(30);
            }
        })))
    }
}

async fn consume(
    mut reply: reqwest::Response,
    catalog: &Mutex<ToolCatalog>,
    last_id: &mut Option<String>,
) -> Result<()> {
    let mut line = Vec::new();
    let mut event = SseEvent::default();
    while let Some(chunk) = reply.chunk().await.map_err(|_| "MCP 通知连接已断开")? {
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            if part.len() + line.len() > FRAME_LIMIT as usize {
                return Err("MCP 帧超过 4 MB".into());
            }
            line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                if let Some(frame) = event.line(
                    std::str::from_utf8(&line).map_err(|_| "MCP 通知不是 UTF-8")?,
                    last_id,
                )? {
                    catalog.lock().unwrap().observe(&frame);
                }
                line.clear();
            }
        }
    }
    Ok(())
}
