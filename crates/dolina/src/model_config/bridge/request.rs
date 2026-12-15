//! Normalize complete conversation history to Chat messages, then encode
//! it for the selected upstream. IDs stay paired across tool rounds.
use super::*;
use std::{collections::VecDeque, sync::Mutex};

#[derive(Default)]
pub(super) struct CallHistory(Mutex<VecDeque<(String, String)>>);
impl CallHistory {
    pub fn put(&self, id: &str, text: &str) {
        if id.is_empty() || text.is_empty() || text.len() > 256 * 1024 {
            return;
        }
        if let Ok(mut entries) = self.0.lock() {
            if entries.len() >= 64 {
                entries.pop_front();
            }
            entries.push_back((id.into(), text.into()));
        }
    }
    fn get(&self, id: &str) -> Option<String> {
        self.0
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|(key, _)| key == id)
            .map(|(_, v)| v.clone())
    }
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], |a| a.as_slice())
}
fn string(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
fn text(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.into();
    }
    list(v)
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
fn id(v: &Value) -> String {
    v.as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()))
}
fn call(key: String, name: &Value, args: &Value) -> Value {
    json!({"type":"function","id":key,"function":{"name":name,"arguments":string(args)}})
}
fn message(role: &str, parts: Vec<Value>, calls: Vec<Value>) -> Value {
    let mut m = json!({"role":role,"content":parts});
    if parts.iter().all(|p| p["type"] == "text") {
        m["content"] = json!(text(&m["content"]))
    }
    if !calls.is_empty() {
        m["tool_calls"] = Value::Array(calls)
    }
    m
}
fn content(v: &Value) -> Result<Value, ()> {
    if let Some(t) = v["text"].as_str() {
        return Ok(json!({"type":"text","text":t}));
    }
    if let Some(url) = v["image_url"].as_str().or(v["image_url"]["url"].as_str()) {
        return Ok(json!({"type":"image_url","image_url":{"url":url}}));
    }
    let data = if v["source"].is_object() {
        &v["source"]
    } else {
        &v["inlineData"]
    };
    if let (Some(mime), Some(b64)) = (
        data["media_type"].as_str().or(data["mimeType"].as_str()),
        data["data"].as_str(),
    ) {
        return Ok(
            json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{b64}")}}),
        );
    }
    Err(())
}
fn messages(api: Api, b: &Value) -> Result<Vec<Value>, ()> {
    if api == Chat {
        return Ok(list(&b["messages"]).to_vec());
    }
    let mut out = vec![];
    let system = match api {
        Google => &b["systemInstruction"]["parts"],
        Responses => &b["instructions"],
        _ => &b["system"],
    };
    if !text(system).is_empty() {
        out.push(json!({"role":"system","content":text(system)}))
    }
    let rows = match api {
        Responses => &b["input"],
        Google => &b["contents"],
        _ => &b["messages"],
    };
    if rows.is_string() {
        out.push(json!({"role":"user","content":rows}));
        return Ok(out);
    }
    let mut pending = VecDeque::new();
    for row in list(rows) {
        match row["type"].as_str() {
            Some("reasoning" | "compaction" | "item_reference") => continue,
            Some("function_call" | "custom_tool_call") => {
                let args = if row["type"] == "custom_tool_call" {
                    json!({"input":row["input"]})
                } else {
                    row["arguments"].clone()
                };
                let item = call(id(&row["call_id"]), &row["name"], &args);
                if let Some(calls) = out.last_mut().and_then(|m| m["tool_calls"].as_array_mut()) {
                    calls.push(item)
                } else {
                    out.push(message("assistant", vec![], vec![item]))
                }
                continue;
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                let result = if row["output"].is_array() {
                    text(&row["output"])
                } else {
                    string(&row["output"])
                };
                out.push(json!({"role":"tool","tool_call_id":row["call_id"],"content":result}));
                continue;
            }
            _ => {}
        }
        let role = match row["role"].as_str() {
            Some("model" | "assistant") => "assistant",
            Some("developer" | "system") => "system",
            _ => "user",
        };
        let items = if api == Google {
            &row["parts"]
        } else {
            &row["content"]
        };
        if items.is_string() {
            out.push(json!({"role":role,"content":items}));
            continue;
        }
        let mut parts = vec![];
        let mut calls = vec![];
        for p in list(items) {
            if p["thought"] == true
                || matches!(p["type"].as_str(), Some("thinking" | "redacted_thinking"))
            {
                continue;
            }
            if p["type"] == "tool_use" {
                calls.push(call(id(&p["id"]), &p["name"], &p["input"]))
            } else if p["type"] == "tool_result" {
                let result = if p["content"].is_string() {
                    string(&p["content"])
                } else if list(&p["content"]).iter().all(|v| v["text"].is_string()) {
                    text(&p["content"])
                } else {
                    p["content"].to_string()
                };
                out.push(json!({"role":"tool","tool_call_id":p["tool_use_id"],"content":result}));
            } else if let Some(c) = p.get("functionCall") {
                let key = id(&c["id"]);
                pending.push_back((c["name"].clone(), key.clone()));
                calls.push(call(key, &c["name"], &c["args"]));
            } else if let Some(r) = p.get("functionResponse") {
                let key = pending
                    .iter()
                    .position(|(n, key)| r["id"].as_str().map_or(n == &r["name"], |id| id == key))
                    .and_then(|i| pending.remove(i))
                    .map(|v| v.1);
                out.push(json!({"role":"tool","tool_call_id":r["id"].as_str().or(key.as_deref()).ok_or(())?,"content":string(&r["response"])}));
            } else {
                parts.push(content(p)?)
            }
        }
        if !parts.is_empty() || !calls.is_empty() {
            out.push(message(role, parts, calls))
        }
    }
    Ok(out)
}

fn tools(api: Api, b: &Value) -> Vec<Value> {
    let mut tools = vec![];
    for item in list(&b["tools"]) {
        let items = if api == Google {
            list(&item["functionDeclarations"])
        } else {
            std::slice::from_ref(item)
        };
        for t in items {
            let t = if api == Chat { &t["function"] } else { t };
            let Some(name) = t["name"].as_str() else {
                continue;
            };
            if api == Responses && t["type"] != "function" {
                continue;
            }
            let schema = t
                .get("input_schema")
                .or(t.get("parameters"))
                .or(t.get("parametersJsonSchema"))
                .cloned()
                .unwrap_or_else(|| json!({"type":"object","properties":{}}));
            tools.push(json!({"name":name,"description":t["description"].as_str().unwrap_or(""),"parameters":schema}));
        }
    }
    tools
}
fn encode_content(api: Api, m: &Value) -> Result<Vec<Value>, ()> {
    let v = &m["content"];
    let mut parts = vec![];
    let block = |s: &str| match api {
        Claude => json!({"type":"text","text":s}),
        Google => json!({"text":s}),
        _ => json!({"type":if m["role"]=="assistant"{"output_text"}else{"input_text"},"text":s}),
    };
    if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
        parts.push(block(s));
    }
    for p in list(v) {
        if let Some(s) = p["text"].as_str() {
            if !s.is_empty() {
                parts.push(block(s));
            }
            continue;
        }
        let url = p["image_url"]["url"].as_str().ok_or(())?;
        if api == Responses {
            parts.push(json!({"type":"input_image","image_url":url}));
            continue;
        }
        let (mime, data) = url
            .strip_prefix("data:")
            .and_then(|v| v.split_once(";base64,"))
            .ok_or(())?;
        parts.push(if api == Google {
            json!({"inlineData":{"mimeType":mime,"data":data}})
        } else {
            json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}})
        });
    }
    Ok(parts)
}

pub(super) fn convert(
    cli: Api,
    api: Api,
    input: &Value,
    model: &agent_core::InjectedModelDef,
    history: &CallHistory,
) -> Result<Value, ()> {
    let mut rows = messages(cli, input)?;
    let id = &model.id;
    if rows.is_empty() {
        return Err(());
    }
    let mut tools = tools(cli, input);
    let limit = input["max_tokens"]
        .as_u64()
        .or(input["max_output_tokens"].as_u64())
        .or(input["generationConfig"]["maxOutputTokens"].as_u64());
    let max = if model.max_tokens > 0 {
        limit.unwrap_or(8192).min(model.max_tokens)
    } else {
        limit.unwrap_or(8192)
    };
    if api == Chat {
        for m in &mut rows {
            if let Some(key) = m["tool_calls"][0]["id"].as_str()
                && let Some(thought) = history.get(key)
            {
                m["reasoning_content"] = json!(thought);
            }
        }
        let mut out = json!({"model":id,"messages":rows,"stream":true,"stream_options":{"include_usage":true}});
        if limit.is_some() {
            out["max_tokens"] = json!(max)
        }
        if !tools.is_empty() {
            out["tools"] = Value::Array(
                tools
                    .into_iter()
                    .map(|f| json!({"type":"function","function":f}))
                    .collect(),
            )
        }
        return Ok(out);
    }
    let mut system = vec![];
    let mut messages = vec![];
    let mut names = std::collections::HashMap::new();
    for m in &rows {
        if m["role"] == "system" || m["role"] == "developer" {
            system.push(text(&m["content"]));
            continue;
        }
        let mut parts = vec![];
        let role = if m["role"] == "assistant" {
            if api == Google { "model" } else { "assistant" }
        } else {
            "user"
        };
        if m["role"] == "tool" {
            let key = m["tool_call_id"].as_str().ok_or(())?;
            let output = string(&m["content"]);
            match api{
                Responses=>{messages.push(json!({"type":"function_call_output","call_id":key,"output":output}));continue},
                Claude=>parts.push(json!({"type":"tool_result","tool_use_id":key,"content":output})),
                _=>parts.push(json!({"functionResponse":{"id":key,"name":names.get(key).ok_or(())?,"response":{"output":output}}})),
            }
        } else {
            parts = encode_content(api, m)?;
        }
        if api == Responses && !parts.is_empty() {
            messages.push(json!({"role":role,"content":parts}));
            parts.clear()
        }
        for c in list(&m["tool_calls"]) {
            let key = c["id"].as_str().ok_or(())?;
            let f = &c["function"];
            names.insert(key, f["name"].as_str().ok_or(())?);
            let args: Value =
                serde_json::from_str(f["arguments"].as_str().ok_or(())?).map_err(|_| ())?;
            match api{
                Responses=>messages.push(json!({"type":"function_call","call_id":key,"name":f["name"],"arguments":f["arguments"]})),
                Claude=>parts.push(json!({"type":"tool_use","id":key,"name":f["name"],"input":args})),
                _=>{
                    let mut part=json!({"functionCall":{"id":key,"name":f["name"],"args":args}});
                    if let Some(sig)=history.get(key){part["thoughtSignature"]=json!(sig)}
                    parts.push(part);
                }
            }
        }
        if !parts.is_empty() {
            let field = if api == Google { "parts" } else { "content" };
            if let Some(last) = messages.last_mut()
                && last["role"] == role
            {
                last[field].as_array_mut().ok_or(())?.extend(parts);
            } else {
                messages.push(json!({"role":role,field:parts}))
            }
        }
    }
    let system = system.join("\n\n");
    let mut out = match api {
        Claude => {
            json!({"model":id,"stream":true,"max_tokens":max,"messages":messages,"system":system})
        }
        Responses => {
            json!({"model":id,"stream":true,"store":false,"instructions":system,"input":messages})
        }
        _ => json!({"contents":messages}),
    };
    if api == Google && !system.is_empty() {
        out["systemInstruction"] = json!({"parts":[{"text":system}]})
    }
    if limit.is_some() {
        match api {
            Google => out["generationConfig"]["maxOutputTokens"] = json!(max),
            Responses => out["max_output_tokens"] = json!(max),
            _ => {}
        }
    }
    if !tools.is_empty() {
        for f in &mut tools {
            match api {
                Claude => {
                    f["input_schema"] = f.as_object_mut().unwrap().remove("parameters").unwrap()
                }
                Google => {
                    f["parametersJsonSchema"] =
                        f.as_object_mut().unwrap().remove("parameters").unwrap()
                }
                _ => f["type"] = json!("function"),
            }
        }
        out["tools"] = if api == Google {
            json!([{"functionDeclarations":tools}])
        } else {
            Value::Array(tools)
        }
    }
    Ok(out)
}
