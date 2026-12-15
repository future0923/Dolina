//! SSE translation. Forward text immediately. Hold tool arguments until
//! complete JSON has arrived so a truncated stream never executes a partial call.
use super::*;
use std::collections::BTreeMap;

type Sender = async_channel::Sender<Result<Frame<Bytes>, std::io::Error>>;
#[derive(Default)]
struct Call {
    key: String,
    name: String,
    args: String,
    signature: String,
}
#[derive(Default)]
struct Decoder {
    calls: BTreeMap<u64, Call>,
    input: u64,
    output: u64,
    complete: bool,
    truncated: bool,
    reasoning: String,
}
impl Decoder {
    fn parse(&mut self, api: Api, v: &Value) -> Result<String, ()> {
        if v.get("error").is_some_and(|e| !e.is_null()) {
            return Err(());
        }
        let mut text = String::new();
        let kind = v["type"].as_str().unwrap_or("");
        let mut usage = &v["usage"];
        match api {
            Chat => {
                let c = &v["choices"][0];
                let d = c.get("delta").unwrap_or(&c["message"]);
                text.push_str(d["content"].as_str().unwrap_or(""));
                self.reasoning
                    .push_str(d["reasoning_content"].as_str().unwrap_or(""));
                for (i, item) in d["tool_calls"].as_array().into_iter().flatten().enumerate() {
                    let call = self
                        .calls
                        .entry(item["index"].as_u64().unwrap_or(i as u64))
                        .or_default();
                    if let Some(id) = item["id"].as_str() {
                        call.key = id.into()
                    }
                    let f = &item["function"];
                    call.name.push_str(f["name"].as_str().unwrap_or(""));
                    call.args.push_str(f["arguments"].as_str().unwrap_or(""));
                }
                if let Some(stop) = c["finish_reason"].as_str() {
                    if stop == "content_filter" {
                        return Err(());
                    }
                    self.complete = true;
                    self.truncated = stop == "length";
                }
            }
            Claude => {
                let index = v["index"].as_u64().unwrap_or(0);
                match kind {
                    "message_start" => usage = &v["message"]["usage"],
                    "content_block_start" => {
                        let b = &v["content_block"];
                        if b["type"] == "tool_use" {
                            let call = self.calls.entry(index).or_default();
                            call.key = b["id"].as_str().ok_or(())?.into();
                            call.name = b["name"].as_str().ok_or(())?.into();
                            if b["input"].as_object().is_some_and(|o| !o.is_empty()) {
                                call.args = b["input"].to_string()
                            }
                        } else if let Some(t) = b["text"].as_str() {
                            text.push_str(t)
                        }
                    }
                    "content_block_delta" => {
                        if let Some(t) = v["delta"]["text"].as_str() {
                            text.push_str(t)
                        }
                        if let Some(s) = v["delta"]["partial_json"].as_str() {
                            self.calls.get_mut(&index).ok_or(())?.args.push_str(s)
                        }
                    }
                    "message_delta" => self.truncated = v["delta"]["stop_reason"] == "max_tokens",
                    "message_stop" => self.complete = true,
                    "error" => return Err(()),
                    _ => {}
                }
            }
            Responses => match kind {
                "response.output_text.delta" => text.push_str(v["delta"].as_str().ok_or(())?),
                "response.output_item.done" if v["item"]["type"] == "function_call" => {
                    self.response_call(v["output_index"].as_u64().unwrap_or(0), &v["item"])?;
                }
                "response.completed" | "response.incomplete" => {
                    usage = &v["response"]["usage"];
                    for (i, item) in v["response"]["output"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                    {
                        if item["type"] == "function_call" {
                            self.response_call(i as u64, item)?
                        }
                    }
                    self.truncated = kind == "response.incomplete";
                    self.complete = true;
                }
                "response.failed" | "error" => return Err(()),
                _ => {}
            },
            Google => {
                usage = &v["usageMetadata"];
                let c = &v["candidates"][0];
                for p in c["content"]["parts"].as_array().into_iter().flatten() {
                    if p["thought"] == true {
                        continue;
                    }
                    if let Some(t) = p["text"].as_str() {
                        text.push_str(t)
                    }
                    if let Some(f) = p.get("functionCall") {
                        self.calls.insert(
                            self.calls.len() as u64,
                            Call {
                                key: f["id"].as_str().unwrap_or("").into(),
                                name: f["name"].as_str().ok_or(())?.into(),
                                args: f["args"].to_string(),
                                signature: p["thoughtSignature"].as_str().unwrap_or("").into(),
                            },
                        );
                    }
                }
                if let Some(stop) = c["finishReason"].as_str() {
                    if !matches!(stop, "STOP" | "MAX_TOKENS") {
                        return Err(());
                    }
                    self.complete = true;
                    self.truncated = stop == "MAX_TOKENS";
                }
            }
        }
        for field in ["prompt_tokens", "input_tokens", "promptTokenCount"] {
            if let Some(n) = usage[field].as_u64() {
                self.input = n
            }
        }
        for field in ["completion_tokens", "output_tokens", "candidatesTokenCount"] {
            if let Some(n) = usage[field].as_u64() {
                self.output = n
            }
        }
        Ok(text)
    }
    fn response_call(&mut self, index: u64, f: &Value) -> Result<(), ()> {
        self.calls.insert(
            index,
            Call {
                key: f["call_id"].as_str().ok_or(())?.into(),
                name: f["name"].as_str().ok_or(())?.into(),
                args: f["arguments"].as_str().ok_or(())?.into(),
                ..Default::default()
            },
        );
        Ok(())
    }
}
pub(super) struct Output {
    api: Api,
    model: String,
    streaming: bool,
    tx: Sender,
    uid: String,
    seq: u64,
    text: String,
    decoder: Decoder,
}
impl Output {
    pub fn new(api: Api, id: &str, streaming: bool, tx: Sender) -> Self {
        Self {
            api,
            model: id.into(),
            streaming,
            tx,
            uid: Uuid::new_v4().simple().to_string(),
            seq: 0,
            text: String::new(),
            decoder: Default::default(),
        }
    }
    async fn send(&self, data: String) -> Result<(), ()> {
        self.tx
            .send(Ok(Frame::data(Bytes::from(data))))
            .await
            .map_err(|_| ())
    }
    async fn event(&mut self, name: &str, mut data: Value) -> Result<(), ()> {
        if !self.streaming {
            return Ok(());
        }
        if !name.is_empty() {
            data["type"] = json!(name)
        }
        if self.api == Responses {
            data["sequence_number"] = json!(self.seq);
            self.seq += 1
        }
        let prefix = if name.is_empty() {
            String::new()
        } else {
            format!("event: {name}\n")
        };
        self.send(format!("{prefix}data: {data}\n\n")).await
    }
    fn response(&self, status: &str, output: Value) -> Value {
        json!({"id":format!("resp_{}",self.uid),"model":self.model,"object":"response","created_at":agent_core::now_ms()/1000,"status":status,"output":output})
    }
    fn chat(&self, delta: Value, finish: Value) -> Value {
        json!({"id":format!("chatcmpl-{}",self.uid),"object":"chat.completion.chunk","model":self.model,"created":agent_core::now_ms()/1000,
            "choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
    }
    async fn push(&mut self, api: Api, v: Value) -> Result<(), ()> {
        let t = self.decoder.parse(api, &v)?;
        if t.is_empty() {
            return Ok(());
        }
        let first = self.text.is_empty();
        self.text.push_str(&t);
        if !self.streaming {
            return Ok(());
        }
        match self.api{
            Claude=>{
                if first{self.event("content_block_start",json!({"index":0,"content_block":{"type":"text","text":""}})).await?}
                self.event("content_block_delta",json!({"index":0,"delta":{"type":"text_delta","text":t}})).await
            }
            Responses=>{
                let key=format!("msg_{}",self.uid);
                if first{
                    self.event("response.output_item.added",json!({"output_index":0,"item":{"id":key,"type":"message","role":"assistant","status":"in_progress","content":[]}})).await?;
                    self.event("response.content_part.added",json!({"output_index":0,"item_id":key,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}})).await?;
                }
                self.event("response.output_text.delta",json!({"output_index":0,"item_id":key,"content_index":0,"delta":t})).await
            }
            Chat=>self.event("",self.chat(json!({"content":t}),Value::Null)).await,
            Google=>self.event("",json!({"candidates":[{"index":0,"content":{"role":"model","parts":[{"text":t}]}}]})).await,
        }
    }
    async fn finish(&mut self, history: &request::CallHistory) -> Result<(), ()> {
        if !self.decoder.complete || (self.decoder.truncated && !self.decoder.calls.is_empty()) {
            return Err(());
        }
        let has_text = !self.text.is_empty();
        let tools = !self.decoder.calls.is_empty();
        if !has_text && !tools {
            return Err(());
        }
        let mut blocks = vec![];
        let limited = self.decoder.truncated;
        let (input, output) = (self.decoder.input, self.decoder.output);
        if has_text {
            match self.api {
                Claude => {
                    blocks.push(json!({"type":"text","text":self.text}));
                    self.event("content_block_stop", json!({"index":0})).await?;
                }
                Responses => {
                    let key = format!("msg_{}", self.uid);
                    let part = json!({"type":"output_text","text":self.text,"annotations":[]});
                    self.event(
                        "response.output_text.done",
                        json!({"output_index":0,"item_id":key,"content_index":0,"text":self.text}),
                    )
                    .await?;
                    self.event(
                        "response.content_part.done",
                        json!({"output_index":0,"item_id":key,"content_index":0,"part":part}),
                    )
                    .await?;
                    let item = json!({"id":key,"type":"message","role":"assistant","status":"completed","content":[part]});
                    self.event(
                        "response.output_item.done",
                        json!({"output_index":0,"item":item}),
                    )
                    .await?;
                    blocks.push(item);
                }
                Google if !self.streaming => blocks.push(json!({"text":self.text})),
                _ => {}
            }
        }
        for (_, mut c) in std::mem::take(&mut self.decoder.calls) {
            let i = blocks.len();
            if c.name.is_empty() {
                return Err(());
            }
            if c.key.is_empty() {
                c.key = format!("call_{}", Uuid::new_v4().simple())
            }
            if c.args.is_empty() {
                c.args = "{}".into()
            }
            let args: Value = serde_json::from_str(&c.args).map_err(|_| ())?;
            if !args.is_object() {
                return Err(());
            }
            history.put(
                &c.key,
                if c.signature.is_empty() {
                    &self.decoder.reasoning
                } else {
                    &c.signature
                },
            );
            match self.api{
                Claude=>{
                    self.event("content_block_start",json!({"index":i,"content_block":{"type":"tool_use","id":c.key,"name":c.name,"input":{}}})).await?;
                    self.event("content_block_delta",json!({"index":i,"delta":{"type":"input_json_delta","partial_json":c.args}})).await?;
                    self.event("content_block_stop",json!({"index":i})).await?;
                    blocks.push(json!({"type":"tool_use","name":c.name,"id":c.key,"input":args}));
                }
                Responses=>{
                    let key=format!("fc_{}_{i}",self.uid);
                    let mut item=json!({"type":"function_call","id":key,"call_id":c.key,"name":c.name,"arguments":"","status":"in_progress"});
                    self.event("response.output_item.added",json!({"output_index":i,"item":item})).await?;
                    self.event("response.function_call_arguments.delta",json!({"output_index":i,"item_id":key,"delta":c.args})).await?;
                    self.event("response.function_call_arguments.done",json!({"output_index":i,"item_id":key,"name":c.name,"arguments":c.args})).await?;
                    item["arguments"]=json!(c.args);item["status"]=json!("completed");
                    self.event("response.output_item.done",json!({"output_index":i,"item":item})).await?;
                    blocks.push(item);
                }
                Google=>blocks.push(json!({"functionCall":{"id":c.key,"name":c.name,"args":args}})),
                Chat=>blocks.push(json!({"index":i,"id":c.key,"type":"function","function":{"name":c.name,"arguments":c.args}})),
            }
        }
        let data = match self.api {
            Claude => {
                let stop = if limited {
                    "max_tokens"
                } else if tools {
                    "tool_use"
                } else {
                    "end_turn"
                };
                self.event("message_delta",json!({"delta":{"stop_reason":stop,"stop_sequence":null},"usage":{"input_tokens":input,"output_tokens":output}})).await?;
                self.event("message_stop", json!({})).await?;
                json!({"id":format!("msg_{}",self.uid),"model":self.model,"role":"assistant","type":"message","content":blocks,"stop_reason":stop,"usage":{"input_tokens":input,"output_tokens":output}})
            }
            Responses => {
                let mut v = self.response(
                    if limited { "incomplete" } else { "completed" },
                    json!(blocks),
                );
                v["usage"] = json!({"input_tokens":input,"output_tokens":output,"total_tokens":input+output});
                if limited {
                    v["incomplete_details"] = json!({"reason":"max_output_tokens"})
                }
                self.event(
                    if limited {
                        "response.incomplete"
                    } else {
                        "response.completed"
                    },
                    json!({"response":v}),
                )
                .await?;
                v
            }
            Google => {
                let v = json!({"candidates":[{"index":0,"content":{"role":"model","parts":blocks},"finishReason":if limited{"MAX_TOKENS"}else{"STOP"}}],
                    "usageMetadata":{"promptTokenCount":input,"candidatesTokenCount":output,"totalTokenCount":input+output}});
                self.event("", v.clone()).await?;
                v
            }
            Chat => {
                let stop = if limited {
                    "length"
                } else if tools {
                    "tool_calls"
                } else {
                    "stop"
                };
                let usage = json!({"prompt_tokens":input,"completion_tokens":output,"total_tokens":input+output});
                if self.streaming {
                    if tools {
                        self.event("", self.chat(json!({"tool_calls":blocks}), Value::Null))
                            .await?
                    }
                    let mut last = self.chat(json!({}), json!(stop));
                    last["usage"] = usage;
                    self.event("", last).await?;
                    return self.send("data: [DONE]\n\n".into()).await;
                }
                json!({"object":"chat.completion","id":self.uid,"model":self.model,"usage":usage,"choices":[{"index":0,"message":{"role":"assistant","content":self.text,"tool_calls":blocks},"finish_reason":stop}]})
            }
        };
        if !self.streaming {
            self.send(data.to_string()).await?
        }
        Ok(())
    }
    pub async fn translate(
        mut self,
        mut response: reqwest::Response,
        api: Api,
        history: &request::CallHistory,
    ) -> Result<(), ()> {
        match self.api{
            Claude=>self.event("message_start",json!({"message":{"id":format!("msg_{}",self.uid),"model":self.model,"role":"assistant","type":"message","content":[],"stop_reason":null,"usage":{"input_tokens":0,"output_tokens":0}}})).await?,
            Responses=>self.event("response.created",json!({"response":self.response("in_progress",json!([]))})).await?,
            Chat=>self.event("",self.chat(json!({"role":"assistant"}),Value::Null)).await?,
            _=>{}
        }
        let mut buf = vec![];
        let mut total = 0;
        let mut data = String::new();
        let mut done = false;
        while !done {
            let chunk = response.chunk().await.map_err(|_| ())?;
            let last = chunk.is_none();
            let chunk = chunk.unwrap_or_else(|| Bytes::from_static(b"\n\n"));
            total += chunk.len();
            if total > LIMIT {
                return Err(());
            }
            buf.extend_from_slice(&chunk);
            let mut pos = 0;
            while let Some(n) = buf[pos..].iter().position(|b| *b == b'\n') {
                let line = std::str::from_utf8(&buf[pos..pos + n])
                    .map_err(|_| ())?
                    .trim_end_matches('\r');
                pos += n + 1;
                if let Some(s) = line.strip_prefix("data:") {
                    data.push_str(s.trim_start());
                    data.push('\n')
                } else if line.starts_with('{') {
                    self.push(api, serde_json::from_str(line).map_err(|_| ())?)
                        .await?
                } else if line.is_empty() && !data.is_empty() {
                    if data.trim() == "[DONE]" {
                        done = true;
                        break;
                    }
                    self.push(api, serde_json::from_str(&data).map_err(|_| ())?)
                        .await?;
                    data.clear();
                }
            }
            buf.drain(..pos);
            if last {
                break;
            }
        }
        self.finish(history).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_emit_incomplete_tool_arguments() {
        smol::block_on(async {
            for reason in [Value::Null, json!("length"), json!("tool_calls")] {
                let (tx, rx) = async_channel::bounded(16);
                let mut out = Output::new(Responses, "chosen", true, tx);
                out.push(Chat,json!({"choices":[{"finish_reason":reason,"delta":{"tool_calls":[{"id":"bad","function":{"name":"read_file","arguments":"{"}}]}}]})).await.unwrap();
                assert!(out.finish(&Default::default()).await.is_err());
                assert!(rx.is_empty());
            }
        });
    }
}
