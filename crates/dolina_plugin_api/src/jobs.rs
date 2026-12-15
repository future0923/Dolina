use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub id: String,
    pub title: String,
    pub version: u32,
    pub schedule: bool,
    pub provider: Provider,
    pub input: Value,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Provider {
    Worker,
    Mcp { server: String, execute: String },
}

pub fn validate(jobs: &[Job], worker: bool) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    if jobs.len() > 32 || jobs.iter().any(|job| {
        job.id.is_empty() || job.id.len() > 64 || !job.id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        || !ids.insert(&job.id) || job.title.trim().is_empty() || job.title.chars().count() > 96 || job.title.chars().any(char::is_control)
        || job.version == 0 || matches!(job.provider, Provider::Worker) != worker
        || !valid_input_schema(&job.input)
    }) { return Err("插件任务的名称、版本、提供方或输入定义无效".into()); }
    Ok(())
}

/// Commands and jobs accept the same bounded, closed object schema.
pub fn valid_input_schema(schema: &Value) -> bool {
    schema["type"] == "object" && valid_schema(schema, 0)
}

fn valid_schema(schema: &Value, depth: usize) -> bool {
    if depth > 6 { return false; }
    let Some(fields) = schema.as_object() else { return false };
    if fields.keys().any(|key| !matches!(key.as_str(), "type"|"properties"|"additionalProperties"|"required"|"items"|"minItems"|"enum")) { return false; }
    if schema.get("enum").is_some_and(|values| !values.is_array()) { return false; }
    match schema["type"].as_str() {
        Some("object") => schema["additionalProperties"] == false &&
            schema["properties"].as_object().is_some_and(|props| props.len() <= 64 && props.values().all(|value|valid_schema(value,depth+1))
            && schema.get("required").is_none_or(|required| required.as_array().is_some_and(|keys|keys.iter().all(|key|key.as_str().is_some_and(|name|props.contains_key(name)))))),
        Some("array") => valid_schema(&schema["items"],depth+1) && schema.get("minItems").is_none_or(Value::is_u64),
        Some("integer"|"boolean"|"string") => true,
        _ => false
    }
}

pub fn accepts(schema: &Value, input: &Value) -> bool {
    if schema.get("enum").is_some_and(|values|values.as_array().is_none_or(|list|!list.contains(input))) { return false; }
    match schema["type"].as_str() {
        Some("object") => input.as_object().is_some_and(|map| {
            schema["required"].as_array().into_iter().flatten().all(|key|key.as_str().is_some_and(|name|map.contains_key(name)))
            && map.iter().all(|(key,value)|accepts(&schema["properties"][key],value))
        }),
        Some("array") => input.as_array().is_some_and(|list|list.len() <= 128 && list.len() as u64 >= schema["minItems"].as_u64().unwrap_or(0) && list.iter().all(|item|accepts(&schema["items"],item))),
        Some("string") => input.as_str().is_some_and(|value|value.len() <= 2048),
        Some("integer") => input.is_i64(),
        Some("boolean") => input.is_boolean(),
        _ => false
    }
}
