use super::*;
use agent_core::InjectedModelDef;
use std::io::{BufRead, BufReader, Read, Write};

const APIS: [Api; 4] = [Chat, Claude, Google, Responses];

fn model() -> InjectedModelDef {
    InjectedModelDef {
        id: "chosen".into(),
        name: "Chosen".into(),
        context_window: 32000,
        max_tokens: 4096,
        image: true,
        reasoning: false,
        pricing: None,
    }
}

fn history() -> Value {
    json!({"messages":[
        {"role":"system","content":"system instruction"},
        {"role":"user","content":[{"type":"text","text":"image prompt"},{"type":"image_url","image_url":{"url":"data:image/png;base64,QUJD"}}]},
        {"role":"assistant","tool_calls":[{"type":"function","id":"call_a","function":{"name":"read_file","arguments":"{\"path\":\"foo\"}"}}]},
        {"role":"tool","tool_call_id":"call_a","content":"result-123"}],
        "tools":[{"type":"function","function":{"name":"read_file","description":"read","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}}]})
}

#[test]
fn history_and_tool_results_survive_every_conversion() {
    let cache = request::CallHistory::default();
    for src in APIS {
        let wire = request::convert(Chat, src, &history(), &model(), &cache).unwrap();
        for dest in APIS {
            let body = request::convert(src, dest, &wire, &model(), &cache).unwrap();
            let back = request::convert(dest, Chat, &body, &model(), &cache).unwrap();
            let msgs = &back["messages"];
            assert_eq!(msgs[0]["content"], "system instruction");
            assert_eq!(msgs[1]["content"], history()["messages"][1]["content"]);
            assert_eq!(msgs[2]["tool_calls"][0]["id"], "call_a");
            assert_eq!(msgs[3]["tool_call_id"], "call_a");
            assert!(msgs[3]["content"].as_str().unwrap().contains("result-123"));
            assert_eq!(back["tools"], history()["tools"]);
        }
    }
}

fn upstream_events(api: Api) -> Vec<Value> {
    match api {
        Chat => vec![
            json!({"choices":[{"delta":{"content":"你好","tool_calls":[{"index":0,"id":"call_a","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"foo\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"completion_tokens":17}}),
        ],
        Claude => vec![
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"你好"}}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","name":"read_file","id":"call_a","input":{}}}),
            json!({"type":"content_block_delta","index":1,"delta":{"partial_json":"{\"path\":\"foo\"}"}}),
            json!({"type":"message_delta","usage":{"output_tokens":17},"delta":{"stop_reason":"tool_use"}}),
            json!({"type":"message_stop"}),
        ],
        Responses => vec![
            json!({"type":"response.output_text.delta","delta":"你好"}),
            json!({"type":"response.completed","response":{"usage":{"output_tokens":17},"output":[{"type":"function_call","call_id":"call_a","name":"read_file","arguments":"{\"path\":\"foo\"}"}]}}),
        ],
        Google => vec![
            json!({"candidates":[{"content":{"parts":[{"text":"你好"},{"functionCall":{"name":"read_file","id":"call_a","args":{"path":"foo"}},"thoughtSignature":"private"}]},"finishReason":"STOP"}],"usageMetadata":{"candidatesTokenCount":17}}),
        ],
    }
}

#[test]
fn adapter_routes_only_authenticated_requests_and_streams_tools() {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap();
    for api in APIS {
        for cli in APIS {
            if cli == api || (cli == Chat && api != Google) {
                continue;
            }
            let socket = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", socket.local_addr().unwrap());
            let provider = InjectedProvider {
                id: "pg-test".into(),
                name: "Test".into(),
                base_url: base.clone(),
                v1_url: format!("{base}/v1"),
                api,
                managed: false,
                api_key: Some("upstream-only".into()),
                models: vec![model()],
            };
            let (_guard, url, token) = start(provider, cli).unwrap();
            let endpoint = match cli {
                Google => "/v1beta/models/chosen:streamGenerateContent",
                Chat => "/v1/chat/completions",
                Claude => "/v1/messages",
                Responses => "/v1/responses",
            };
            let url = format!("{url}{endpoint}");
            let mut body =
                request::convert(Chat, cli, &history(), &model(), &Default::default()).unwrap();
            assert_eq!(client.post(&url).json(&body).send().unwrap().status(), 401);
            if cli != Google {
                body["model"] = json!("unlisted");
                assert_eq!(
                    client
                        .post(&url)
                        .bearer_auth(&token)
                        .json(&body)
                        .send()
                        .unwrap()
                        .status(),
                    400
                );
                body["model"] = json!("chosen");
            }
            let serve = std::thread::spawn(move || {
                let (mut stream, _) = socket.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut head).unwrap() > 0)
                }
                let wanted = match api {
                    Google => "x-goog-api-key: upstream-only",
                    Claude => "x-api-key: upstream-only",
                    _ => "authorization: Bearer upstream-only",
                };
                assert!(
                    head.lines().any(|line| line.eq_ignore_ascii_case(wanted)),
                    "expected {wanted} in {head:?}"
                );
                let len = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut bytes = vec![0; len];
                reader.read_exact(&mut bytes).unwrap();
                let input: Value = serde_json::from_slice(&bytes).unwrap();
                assert!(input.to_string().contains("result-123"));
                let mut data="HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n: hello\r\n\r\n".to_owned();
                for event in upstream_events(api) {
                    data.push_str(&format!("data: {event}\r\n\r\n"))
                }
                for chunk in data.as_bytes().chunks(13) {
                    stream.write_all(chunk).unwrap();
                }
            });
            let response = client
                .post(&url)
                .bearer_auth(&token)
                .json(&body)
                .send()
                .unwrap();
            assert_eq!(response.status(), 200);
            let text = response.text().unwrap();
            serve.join().unwrap();
            for marker in ["你好", "call_a", "read_file", "foo", "17"] {
                assert!(text.contains(marker), "{marker} missing from {text}");
            }
            assert!(!text.contains("private") && !text.contains("upstream-only"));
        }
    }
}
