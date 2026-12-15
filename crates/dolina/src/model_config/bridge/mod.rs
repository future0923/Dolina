//! Session-scoped translation for a CLI whose wire format differs from the
//! provider. Only the CLI sees the short-lived loopback credential. The upstream
//! URL and credential are fixed at launch and never come from incoming requests.
mod request;
mod stream;
#[cfg(test)]
mod tests;

use crate::agents::AgentKind;
use Api::{
    AnthropicMessages as Claude, GoogleGenerativeAi as Google, OpenaiCompletions as Chat,
    OpenaiResponses as Responses,
};
use agent_core::{InjectedProvider, ModelInjection, WireApi as Api};
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response,
    body::{Bytes, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{convert::Infallible, net::TcpListener, sync::Arc, time::Duration};
use uuid::Uuid;

type Body = UnsyncBoxBody<Bytes, std::io::Error>;
type Reply = Response<Body>;
const LIMIT: usize = 32 * 1024 * 1024;
pub(crate) struct Bridge {
    _stop: async_channel::Sender<()>,
}

fn target(a: AgentKind, api: Api) -> Api {
    match a {
        AgentKind::Codex => Responses,
        AgentKind::Claude => Claude,
        AgentKind::Gemini => Google,
        AgentKind::OpenCode if api == Google => Chat,
        _ => api,
    }
}

pub(crate) fn prepare(
    a: AgentKind,
    injection: &mut Option<ModelInjection>,
) -> Result<Vec<Bridge>, String> {
    let mut bridges = vec![];
    let Some(selection) = injection else {
        return Ok(bridges);
    };
    for p in &mut selection.providers {
        let cli = target(a, p.api);
        if p.managed || p.api == cli {
            continue;
        }
        let (guard, url, key) =
            start(p.clone(), cli).map_err(|e| format!("无法连接本机模型服务：{e}"))?;
        p.api = cli;
        p.v1_url = format!("{url}/v1");
        p.base_url = url;
        p.api_key = Some(key);
        bridges.push(guard);
    }
    Ok(bridges)
}

struct Route {
    provider: InjectedProvider,
    cli: Api,
    token: String,
    client: reqwest::Client,
    history: request::CallHistory,
}

fn start(
    provider: InjectedProvider,
    cli: Api,
) -> Result<(Bridge, String, String), Box<dyn std::error::Error>> {
    let socket = TcpListener::bind(("127.0.0.1", 0))?;
    socket.set_nonblocking(true)?;
    let url = format!("http://{}", socket.local_addr()?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(180))
        .build()?;
    let token = Uuid::new_v4().simple().to_string();
    let route = Arc::new(Route {
        provider,
        cli,
        client,
        token: token.clone(),
        history: Default::default(),
    });
    let (stop, rx) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("model-bridge".into())
        .spawn(move || {
            runtime.block_on(async move {
                let Ok(listener) = tokio::net::TcpListener::from_std(socket) else {
                    return;
                };
                let permits = Arc::new(tokio::sync::Semaphore::new(16));
                let serve = async move {
                    while let Ok((socket, _)) = listener.accept().await {
                        let Ok(permit) = permits.clone().try_acquire_owned() else {
                            continue;
                        };
                        let route = route.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let service = service_fn(move |request| {
                                let route = route.clone();
                                async move { Ok::<_, Infallible>(route.handle(request).await) }
                            });
                            let _ = http1::Builder::new()
                                .timer(hyper_util::rt::TokioTimer::new())
                                .header_read_timeout(Duration::from_secs(15))
                                .serve_connection(TokioIo::new(socket), service)
                                .await;
                        });
                    }
                };
                smol::future::race(serve, async move {
                    let _ = rx.recv().await;
                })
                .await;
            });
        })?;
    Ok((Bridge { _stop: stop }, url, token))
}

fn reply(status: u16, value: Value) -> Reply {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(
            Full::new(Bytes::from(value.to_string()))
                .map_err(|x| match x {})
                .boxed_unsync(),
        )
        .unwrap()
}
fn error(status: u16, detail: &str) -> Reply {
    reply(
        status,
        json!({"type":"error","error":{"type":"api_error","code":status,"message":detail}}),
    )
}

impl Route {
    async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Reply {
        let auth = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok());
        let ok = auth("authorization").and_then(|s| s.strip_prefix("Bearer ")) == Some(&self.token)
            || auth("x-api-key") == Some(&self.token)
            || auth("x-goog-api-key") == Some(&self.token);
        if !ok {
            return error(401, "本机会话凭据无效");
        }
        let path = req.uri().path().to_owned();
        let route = match self.cli {
            Chat => path == "/v1/chat/completions",
            Responses => path == "/v1/responses",
            Claude => matches!(path.as_str(), "/v1/messages" | "/v1/messages/count_tokens"),
            Google => {
                path.starts_with("/v1beta/models/")
                    && path.rsplit_once(':').is_some_and(|(_, op)| {
                        matches!(
                            op,
                            "generateContent" | "streamGenerateContent" | "countTokens"
                        )
                    })
            }
        };
        if req.method() != hyper::Method::POST || !route {
            return error(404, "不支持的模型请求");
        }
        let Ok(Ok(data)) = tokio::time::timeout(
            Duration::from_secs(30),
            Limited::new(req.into_body(), LIMIT).collect(),
        )
        .await
        else {
            return error(413, "请求过大或超时");
        };
        let bytes = data.to_bytes();
        let Ok(input) = serde_json::from_slice::<Value>(&bytes) else {
            return error(400, "模型请求格式无效");
        };
        if path.ends_with("count_tokens") || path.ends_with(":countTokens") {
            // These are local estimates for CLI context budgeting only.
            let n = bytes.len().div_ceil(3);
            return reply(
                200,
                if self.cli == Google {
                    json!({"totalTokens":n})
                } else {
                    json!({"input_tokens":n})
                },
            );
        }
        let id = if self.cli == Google {
            path.trim_start_matches("/v1beta/models/")
                .rsplit_once(':')
                .unwrap()
                .0
        } else {
            input["model"].as_str().unwrap_or_default()
        };
        let Some(model) = self.provider.models.iter().find(|m| m.id == id) else {
            return error(400, "请重新选择已配置的模型");
        };
        let streaming = input["stream"] == true || path.ends_with(":streamGenerateContent");
        let upstream = self.provider.api;
        let Ok(body) = request::convert(self.cli, upstream, &input, model, &self.history) else {
            return error(400, "供应商不支持本次请求的内容或工具格式");
        };
        let base = self.provider.v1_url.trim_end_matches('/');
        let url = match upstream {
            Chat => format!("{base}/chat/completions"),
            Responses => format!("{base}/responses"),
            Claude => format!("{base}/messages"),
            Google => {
                let Ok(mut url) = reqwest::Url::parse(base) else {
                    return error(400, "供应商地址无效");
                };
                let Ok(mut segments) = url.path_segments_mut() else {
                    return error(400, "供应商地址无效");
                };
                segments.push("models").extend(id.split('/'));
                drop(segments);
                format!("{url}:streamGenerateContent?alt=sse")
            }
        };
        let mut send = self.client.post(url).json(&body);
        if upstream == Claude {
            send = send.header("anthropic-version", "2023-06-01")
        }
        if let Some(key) = &self.provider.api_key {
            send = match upstream {
                Google => send.header("x-goog-api-key", key),
                Claude => send.header("x-api-key", key),
                _ => send.bearer_auth(key),
            };
        }
        let Ok(response) = send.send().await else {
            return error(502, "无法连接模型供应商，请检查服务地址和网络");
        };
        if !response.status().is_success() {
            let status = response.status().as_u16();
            return error(
                status,
                match status {
                    401 | 403 => "供应商拒绝访问，请在模型设置中检查密钥和模型权限",
                    429 => "供应商请求受限，请稍后重试",
                    _ => "模型请求失败，请检查供应商的模型、接口和可用额度",
                },
            );
        }
        let (tx, rx) = async_channel::bounded::<Result<Frame<Bytes>, std::io::Error>>(16);
        let output = stream::Output::new(self.cli, id, streaming, tx.clone());
        let run = async move {
            if output
                .translate(response, upstream, &self.history)
                .await
                .is_err()
            {
                let _ = tx
                    .send(Err(std::io::Error::other(
                        "供应商返回了无效或中断的模型响应",
                    )))
                    .await;
            }
        };
        tokio::spawn(run);
        if !streaming {
            return match rx.recv().await {
                Ok(Ok(frame)) => Response::builder()
                    .header("content-type", "application/json")
                    .body(
                        Full::new(frame.into_data().expect("data frame"))
                            .map_err(|x| match x {})
                            .boxed_unsync(),
                    )
                    .unwrap(),
                _ => error(502, "供应商响应中断"),
            };
        }
        Response::builder()
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .body(StreamBody::new(rx).boxed_unsync())
            .unwrap()
    }
}
