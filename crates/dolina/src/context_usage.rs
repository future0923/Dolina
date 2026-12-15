//! Read-only usage sources that aren't available on the live Agent wires.
use std::{collections::BTreeMap, fs, io::{BufRead, BufReader, Read}, path::{Path, PathBuf}, time::Duration};

use agent_core::{ModelCost, ModelInfo, TokenTotals};
use serde_json::Value;

use crate::agents::AgentKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostSource { Native, Magpie, Estimate }

#[derive(Default)]
pub struct Supplement {
    pub file: Option<PathBuf>,
    gemini_children: BTreeMap<String, Value>,
    pub tokens: Option<TokenTotals>,
    pub native_cost: Option<f64>,
    pub estimate: Option<(f64, CostSource)>,
}

impl Supplement {
    pub fn apply_child_results(&self, runner: &mut agent_core::StageRunner) -> bool {
        let mut changed = false;
        for (id, result) in &self.gemini_children {
            let needs_result = runner.driver().items().iter().any(|row| matches!(&row.kind,
                agent_core::ItemKind::Tool(t) if t.call_id == *id && t.input["subagent_type"] == result["role"]
                    && t.input["dolina_subagent"].is_object()
                    && t.status == agent_core::ToolStatus::Done && t.output.is_empty()));
            if needs_result {
                runner.receive(agent_core::Output::Frame { at: agent_core::now_ms(), frame: serde_json::json!({
                    "method":"dolina/gemini-subagent-result","params":result
                }) });
                changed = true;
            }
        }
        changed
    }
}

fn gemini_child_results(message: &Value) -> Vec<Value> {
    message["toolCalls"].as_array().into_iter().flatten().filter_map(|call| {
        if call["name"] != "invoke_agent" || call["status"] != "success" { return None; }
        let id = call["id"].as_str()?;
        let role = call["args"]["agent_name"].as_str()?;
        let output = call["result"].as_array()?.iter().find_map(|part| {
            let reply = &part["functionResponse"];
            (reply["id"] == id && reply["name"] == "invoke_agent").then(|| reply["response"]["output"].as_str()).flatten()
        })?;
        let reason = output.lines().nth(1).and_then(|s| s.strip_prefix("Termination Reason: "));
        Some(serde_json::json!({"call":id, "role":role, "failed":reason.is_some_and(|r| r != "GOAL"),
            "text":agent_core::text::tail(output.to_owned())}))
    }).collect()
}

pub fn read(
    agent: AgentKind, session: &str, program: Option<&Path>, cwd: &Path, models: &[ModelInfo],
    wire: Option<TokenTotals>, model: Option<ModelInfo>, allow_magpie: bool,
) -> Supplement {
    let mut out = match agent {
        AgentKind::OpenCode => {
            let Some(value) = program.and_then(|bin| agent_acp::native_export(bin, cwd, session)) else { return Supplement::default(); };
            opencode(&value)
        }
        AgentKind::Gemini => {
            let managed = model.as_ref().is_some_and(|m| m.provider.starts_with("pg-"));
            gemini(session, models, managed).unwrap_or_default()
        }
        AgentKind::Claude => Supplement { file: claude_file(cwd, session), ..Default::default() },
        _ => Supplement::default(),
    };
    if allow_magpie && matches!(agent, AgentKind::Codex | AgentKind::Gemini)
        && let Some(tokens) = out.tokens.as_ref().or(wire.as_ref())
        && let Some(cost) = magpie_cost(agent.descriptor().id, session, tokens)
    {
        out.estimate = Some((cost, CostSource::Magpie));
    }
    if out.estimate.is_none() && agent == AgentKind::Codex
        && let (Some(tokens), Some(model)) = (wire.as_ref(), model.as_ref())
        && let Some(price) = (model.cost.input > 0. && model.cost.output > 0.).then_some(model.cost)
            .or_else(|| {
                let provider = if model.provider == "codex" { "openai" } else { &model.provider };
                catalog_price(&local_catalog()?, provider, &model.id)
            })
    {
        out.estimate = tokens.estimate(price).map(|cost| (cost, CostSource::Estimate));
    }
    out
}

fn local_catalog() -> Option<Value> {
    let dirs = [std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from),
        dirs::home_dir().map(|dir| dir.join(".cache"))];
    for dir in dirs.into_iter().flatten() {
        for file in [dir.join("magpie/models.json"), dir.join("opencode/models.json")] {
            if let Ok(file) = fs::File::open(file)
                && let Ok(value) = serde_json::from_reader(BufReader::new(file.take(16 * 1024 * 1024)))
            { return Some(value); }
        }
    }
    None
}

fn catalog_price(catalog: &Value, provider: &str, model: &str) -> Option<ModelCost> {
    let price = &catalog[provider]["models"][model]["cost"];
    Some(ModelCost {
        input: price["input"].as_f64()?, output: price["output"].as_f64()?,
        cache_read: price["cache_read"].as_f64().unwrap_or_default(),
        cache_write: price["cache_write"].as_f64().unwrap_or_default(),
    })
}

fn opencode(export: &Value) -> Supplement {
    let Some(messages) = export["messages"].as_array() else { return Supplement::default(); };
    let mut totals = TokenTotals::default();
    let mut cost = Some(0.);
    let mut count = 0;
    for entry in messages {
        let message = entry.get("info").unwrap_or(entry);
        if message["type"] != "assistant" && message["role"] != "assistant" { continue; }
        let tokens = &message["tokens"];
        if !tokens.is_object() { continue; }
        count += 1;
        TokenTotals::add(&mut totals.input, tokens["input"].as_u64());
        TokenTotals::add(&mut totals.output, tokens["output"].as_u64().map(|n| n.saturating_add(tokens["reasoning"].as_u64().unwrap_or_default())));
        TokenTotals::add(&mut totals.cache_read, tokens["cache"]["read"].as_u64());
        TokenTotals::add(&mut totals.cache_write, tokens["cache"]["write"].as_u64());
        cost = cost.zip(message["cost"].as_f64()).map(|(a,b)| a+b);
    }
    if count == 0 { return Supplement::default(); }
    sum_total(&mut totals);
    Supplement { tokens: Some(totals), native_cost: cost, ..Default::default() }
}

fn sum_total(totals: &mut TokenTotals) {
    if totals.input.is_some() && totals.output.is_some() {
        totals.total = Some([totals.input, totals.output, totals.cache_read, totals.cache_write]
            .into_iter().flatten().fold(0, u64::saturating_add));
    }
}

fn safe_id(session: &str) -> bool {
    !session.is_empty() && session.len() <= 128 && session.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn claude_file(cwd: &Path, session: &str) -> Option<PathBuf> {
    if !safe_id(session) { return None; }
    let root = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| dirs::home_dir().map(|p| p.join(".claude")))?;
    let project: String = cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let file = root.join("projects").join(project).join(format!("{session}.jsonl"));
    file.is_file().then_some(file)
}

pub(crate) fn gemini(session: &str, models: &[ModelInfo], managed: bool) -> Option<Supplement> {
    if !safe_id(session) || session.len() < 8 { return None; }
    let home = if managed {
        agent_acp::GeminiAdapter::managed_home(&agent_core::data_dir())
    } else {
        std::env::var_os("GEMINI_CLI_HOME").filter(|p| !p.is_empty()).map(PathBuf::from).or_else(dirs::home_dir)?
    };
    let legacy = (!managed && std::env::var_os("GEMINI_CLI_HOME").is_some()).then(|| home.join("tmp"));
    for root in std::iter::once(home.join(".gemini/tmp")).chain(legacy) {
        let Ok(dirs) = fs::read_dir(root) else { continue; };
        for entry in dirs.flatten().take(4096) {
            let Ok(chats) = fs::read_dir(entry.path().join("chats")) else { continue; };
            for entry in chats.flatten() {
                let path = entry.path();
                let Some(name) = path.file_stem().and_then(|n| n.to_str()) else { continue; };
                if !name.starts_with("session-") || !name.ends_with(&session[..8]) { continue; }
                if let Some(mut usage) = gemini_transcript(&path, session, models) {
                    usage.file = Some(path);
                    return Some(usage);
                }
            }
        }
    }
    None
}

fn gemini_transcript(path: &Path, session: &str, models: &[ModelInfo]) -> Option<Supplement> {
    let file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > 32 * 1024 * 1024 { return None; }
    let file = BufReader::new(file.take(32 * 1024 * 1024 + 1));
    let mut messages = Vec::new();
    if path.extension().is_some_and(|e| e == "json") {
        let snapshot: Value = serde_json::from_reader(file).ok()?;
        if snapshot["sessionId"] != session { return None; }
        for message in snapshot["messages"].as_array()? {
            messages.push(serde_json::json!({"id":message["id"],"model":message["model"],"tokens":message["tokens"],
                "children":gemini_child_results(message)}));
        }
    } else {
        let mut lines = file.lines();
        let header: Value = serde_json::from_str(&lines.next()?.ok()?).ok()?;
        if header["sessionId"] != session { return None; }
        for line in lines {
            let line = line.ok()?;
            let Ok(mut entry) = serde_json::from_str::<Value>(&line) else { continue; };
            if let Some(id) = entry["$rewindTo"].as_str() {
                if let Some(index) = messages.iter().position(|m| m["id"] == id) { messages.truncate(index + 1); }
                else { return None; }
            } else if entry["$patch"].is_object() {
                let patch = &entry["$patch"];
                let id = patch["id"].as_str()?;
                if let Some(message) = messages.iter_mut().find(|m| m["id"] == id) {
                    for key in ["model", "tokens"] {
                        if let Some(value) = patch.get(key) { message[key] = value.clone(); }
                    }
                    if patch.get("toolCalls").is_some() {
                        message["children"] = serde_json::json!(gemini_child_results(patch));
                    }
                }
            } else if entry["id"].is_string() {
                // Keep only the usage counters and the result of a native delegation.
                let model = entry["model"].take();
                let tokens = entry["tokens"].take();
                messages.push(serde_json::json!({"id":entry["id"],"model":model,"tokens":tokens,"children":gemini_child_results(&entry)}));
            }
        }
    }
    let mut per_model: BTreeMap<String, TokenTotals> = BTreeMap::new();
    let mut totals = TokenTotals::default();
    let mut gemini_children = BTreeMap::new();
    for message in messages {
        for result in message["children"].as_array().into_iter().flatten() {
            if let Some(id) = result["call"].as_str() { gemini_children.insert(id.to_owned(), result.clone()); }
        }
        let value = &message["tokens"];
        if !value.is_object() { continue; }
        let cache = value["cached"].as_u64();
        let input = value["input"].as_u64().map(|n| n.saturating_sub(cache.unwrap_or_default()));
        let output = value["output"].as_u64().map(|n| n.saturating_add(value["thoughts"].as_u64().unwrap_or_default()));
        let model = message["model"].as_str().unwrap_or_default();
        for tokens in [&mut totals, per_model.entry(model.into()).or_default()] {
            TokenTotals::add(&mut tokens.input, input);
            TokenTotals::add(&mut tokens.output, output);
            TokenTotals::add(&mut tokens.cache_read, cache);
        }
    }
    if per_model.is_empty() { return Some(Supplement { gemini_children, ..Default::default() }); }
    // The Google Gemini record has no separate write-token accounting.
    totals.cache_write = per_model.keys().all(|model| model.starts_with("gemini-")).then_some(0);
    sum_total(&mut totals);
    let catalog = local_catalog();
    let estimate = per_model.into_iter().try_fold(0., |sum, (id, mut tokens)| {
        tokens.cache_write = Some(0); // Not a charge category in the Gemini usage record.
        let price = price_for(models, &id).or_else(|| {
            let (provider, model) = id.split_once('/').or_else(|| id.starts_with("gemini-").then_some(("google", id.as_str())))?;
            catalog_price(catalog.as_ref()?, provider, model)
        })?;
        Some(sum + tokens.estimate(price)?)
    }).map(|cost| (cost, CostSource::Estimate));
    Some(Supplement { tokens: Some(totals), estimate, gemini_children, ..Default::default() })
}

fn price_for(models: &[ModelInfo], id: &str) -> Option<ModelCost> {
    if id.is_empty() { return None; }
    let mut prices = models.iter().filter(|model| model.id == id || format!("{}/{}", model.provider, model.id) == id)
        .map(|model| model.cost).filter(|p| p.input > 0. && p.output > 0.);
    let price = prices.next()?;
    prices.all(|p| p == price).then_some(price)
}

fn magpie_cost(agent: &str, session: &str, tokens: &TokenTotals) -> Option<f64> {
    if !safe_id(session) { return None; }
    // Use the same bounded subprocess probe as our other local tools.
    let body = agent_core::probe_stdout_bounded(
        std::process::Command::new("curl").args([
            "-q", "--noproxy", "*", "--max-time", "2", "--fail", "--silent", "--get",
            "http://127.0.0.1:3425/v1/magpie/usage/requests",
            "--data-urlencode", &format!("agent={agent}"),
            "--data-urlencode", &format!("q={session}"),
            "--data-urlencode", "period=all", "--data-urlencode", "limit=200",
        ]),
        Duration::from_secs(3),
        &[0],
        2 * 1024 * 1024,
    ).ok()?;
    let value: Value = serde_json::from_str(&body).ok()?;
    matching_cost(&value, agent, session, tokens)
}

fn matching_cost(value: &Value, agent: &str, session: &str, tokens: &TokenTotals) -> Option<f64> {
    let rows = value["rows"].as_array()?;
    if rows.is_empty() || value["total"].as_u64()? != rows.len() as u64 { return None; }
    let mut observed = [0u64; 4];
    let mut cost = 0.;
    for row in rows {
        // q is a text search, not an exact filter. A shared Codex header can
        // also include agent-side calls or retries that aren't this chat.
        if row["agent"] != agent || row["session"] != session || row["priced"] != true { return None; }
        let amount = row["cost"].as_f64()?;
        if !amount.is_finite() || amount < 0. { return None; }
        cost += amount;
        for (total, key) in observed.iter_mut().zip(["in", "out", "cache_read", "cache_write"]) {
            *total = total.checked_add(row[key].as_u64()?)?;
        }
    }
    ([tokens.input?, tokens.output?, tokens.cache_read?, tokens.cache_write?] == observed).then_some(cost)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn gemini_subagent_result_uses_the_matching_native_response() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut call = json!({"id":"call1","name":"invoke_agent","status":"success","args":{"agent_name":"verify-check"},
            "result":[{"functionResponse":{"id":"other","name":"invoke_agent","response":{"output":"wrong"}}},
                {"functionResponse":{"id":"call1","name":"invoke_agent","response":{
                    "output":"Subagent 'verify-check' finished.\nTermination Reason: ERROR_NO_COMPLETE_TASK_CALL\nResult:\npartial"}}}]});
        let patched = json!({"$patch":{"id":"m1","toolCalls":[call.clone()]}});
        call["id"] = json!("call2");
        let lines = [json!({"sessionId":"12345678"}), json!({"id":"m1"}), patched, json!({"id":"m2","toolCalls":[call]})];
        fs::write(&path, lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
        assert!(gemini_transcript(&path, "different", &[]).is_none());
        let children = gemini_transcript(&path, "12345678", &[]).unwrap().gemini_children;
        assert_eq!(children.len(), 1);
        assert_eq!(children["call1"]["role"], "verify-check");
        assert_eq!(children["call1"]["failed"], true);
        assert!(children["call1"]["text"].as_str().unwrap().ends_with("partial"));
    }

    #[test]
    fn shared_or_partial_magpie_ledger_is_not_the_sessions_cost() {
        let tokens = TokenTotals { input: Some(10), output: Some(2), cache_read: Some(0), cache_write: Some(0), ..Default::default() };
        let mut value = json!({"total":1,"rows":[{"agent":"codex","session":"thread","priced":true,
            "in":10,"out":2,"cache_read":0,"cache_write":0,"cost":0.25}]});
        assert_eq!(matching_cost(&value, "codex", "thread", &tokens), Some(0.25));
        value["rows"][0]["in"] = json!(11);
        assert_eq!(matching_cost(&value, "codex", "thread", &tokens), None);
    }

    #[test]
    fn native_opencode_cache_zero_is_distinct_from_missing() {
        let value = json!({"messages":[{"type":"assistant","cost":0,
            "tokens":{"input":4,"output":5,"cache":{"read":3,"write":0}}}]});
        let usage = opencode(&value);
        assert_eq!(usage.tokens.unwrap().cache_write, Some(0));
        let mut missing = value;
        missing["messages"][0]["tokens"]["cache"].as_object_mut().unwrap().remove("write");
        assert_eq!(opencode(&missing).tokens.unwrap().cache_write, None);
    }
}
