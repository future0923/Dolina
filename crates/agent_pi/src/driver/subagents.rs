//! Pi's optional pi-subagents extension. Only structured results from the
//! subagent tool (or its own async run ID) are evidence of actual members.
use super::*;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Subagents {
    runs: HashMap<String, usize>,
    snapshot: Value,
    pub(super) background: HashSet<usize>,
    open: HashMap<usize, Vec<usize>>,
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().filter(|s| !s.trim().is_empty())
}

fn failed(result: &Value) -> bool {
    result["stopReason"] == "error"
        || result["exitCode"].as_i64().unwrap_or(0) != 0
        || result["error"] == true
        || result["isError"] == true
        || field(result, "error").is_some()
        || field(result, "errorMessage").is_some()
}

fn output(result: &Value) -> String {
    if (failed(result) || result["stopReason"] == "aborted")
        && let Some(error) = field(result, "errorMessage")
            .or_else(|| field(result, "error"))
            .or_else(|| field(result, "stderr"))
    {
        return tail(error.to_owned());
    }
    result["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .filter(|m| m["role"] == "assistant")
        .filter_map(|m| crate::protocol::MessageContent::deserialize(&m["content"]).ok())
        .map(|content| content.plain_text())
        .find(|text| !text.is_empty())
        .map(tail)
        .unwrap_or_default()
}

// Do not log growing child transcripts on each progress update.
pub(super) fn compact(details: &Value) -> Value {
    let results = details["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            json!({"agent":r["agent"], "task":r["task"], "step":r["step"], "model":r["model"],
            "error":failed(r), "finished":r["finished"], "stopReason":r["stopReason"], "exitCode":r["exitCode"],
            "messages":[{"role":"assistant","content":output(r)}]})
        })
        .collect::<Vec<_>>();
    json!({"results":results, "asyncId":details["asyncId"]})
}

fn async_status(state: &Value) -> Option<ToolStatus> {
    Some(match state.as_str()? {
        "queued" => ToolStatus::Pending,
        "running" | "paused" => ToolStatus::Running,
        "complete" => ToolStatus::Done,
        "failed" | "rejected" => ToolStatus::Failed,
        "stopped" | "partial" => ToolStatus::Stopped,
        _ => return None,
    })
}

fn active(status: ToolStatus) -> bool {
    matches!(status, ToolStatus::Running | ToolStatus::Pending)
}

impl PiDriver {
    pub(super) fn is_subagent(&self, index: usize) -> bool {
        matches!(&self.items[index].kind, ItemKind::Tool(t) if t.name == "subagent")
    }

    fn member(
        &mut self,
        parent: usize,
        key: &str,
        input: Value,
        status: ToolStatus,
        output: String,
    ) -> usize {
        // Scope by parent item since Pi can reuse a call ID on a later turn.
        let id = format!("pi:{}:subagent:{key}", self.items[parent].id);
        let index = self.tool_item(&id, "Task");
        let tool = self.tool_mut(index).unwrap();
        if active(tool.status)
            && !(tool.status == status && tool.input == input && tool.output == output)
        {
            tool.input = input;
            tool.status = status;
            tool.output = output;
            self.touch(index);
        }
        index
    }

    pub(super) fn subagent_results(
        &mut self,
        parent: usize,
        details: &Value,
        complete: bool,
        error: bool,
    ) {
        if !self.is_subagent(parent) {
            return;
        }
        let mut occurrences = HashMap::new();
        for (i, result) in details["results"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let (Some(agent), Some(task)) = (field(result, "agent"), field(result, "task")) else {
                continue;
            };

            let status = if !complete && result["finished"] != true {
                ToolStatus::Running
            } else if result["stopReason"] == "aborted" {
                ToolStatus::Stopped
            } else if failed(result) {
                ToolStatus::Failed
            } else if result["finished"] == true
                || (result["finished"] != false
                    && (result["exitCode"] == 0 || result["stopReason"] == "stop"))
            {
                ToolStatus::Done
            } else if error {
                ToolStatus::Failed
            } else {
                ToolStatus::Stopped
            };
            let step = result["step"].as_u64().unwrap_or(i as u64);
            let ordinal = occurrences.entry(step).or_insert(0);
            let key = format!("{step}:{ordinal}");
            *ordinal += 1;
            let input = json!({"subagent_type":agent, "prompt":task, "model":result["model"]});
            let index = self.member(parent, &key, input, status, output(result));
            let open = self.subagents.open.entry(parent).or_default();
            if active(status) && !open.contains(&index) {
                open.push(index);
            }
        }
        if complete {
            for index in self.subagents.open.remove(&parent).unwrap_or_default() {
                let message = self.tool_mut(parent).unwrap().output.clone();
                if let Some(tool) = self.tool_mut(index)
                    && active(tool.status)
                {
                    tool.status = if error {
                        ToolStatus::Failed
                    } else {
                        ToolStatus::Stopped
                    };
                    if error {
                        tool.output = message;
                    }
                    self.touch(index);
                }
            }
            if details["results"].as_array().is_some_and(Vec::is_empty)
                && !error
                && let Some(id) = field(details, "asyncId")
            {
                self.subagents.runs.insert(id.to_owned(), parent);
                self.update_async();
            }
        }
    }

    pub(super) fn widget(&mut self, frame: &Value) {
        if frame["type"] != "extension_ui_request"
            || frame["method"] != "setWidget"
            || frame["widgetKey"] != "subagent-async"
        {
            return;
        }
        for line in frame["widgetLines"].as_array().into_iter().flatten() {
            if let Some(data) = line
                .as_str()
                .and_then(|s| s.strip_prefix("PI_SUBAGENT_ASYNC_JSON:"))
                && let Ok(snapshot) = serde_json::from_str::<Value>(data)
                && snapshot["kind"] == "pi-subagents.async-status-snapshot"
                && snapshot["version"] == 1
                && snapshot["runs"].is_array()
            {
                self.subagents.snapshot = snapshot;
                self.update_async();
            }
        }
    }

    fn update_async(&mut self) {
        let snapshot = self.subagents.snapshot.take();
        for run in snapshot["runs"].as_array().into_iter().flatten() {
            let Some(id) = field(run, "id") else { continue };
            let Some(&parent) = self.subagents.runs.get(id) else {
                continue;
            };
            let mut settled = async_status(&run["state"]).is_some_and(|s| !active(s));
            for child in run["children"].as_array().into_iter().flatten() {
                if child["kind"] != "step" {
                    continue;
                }
                let (Some(key), Some(agent), Some(status)) = (
                    field(child, "id"),
                    field(child, "agent"),
                    async_status(&child["state"]),
                ) else {
                    continue;
                };
                let input = json!({"subagent_type":agent, "prompt":"", "model":child["model"]});
                let index = self.member(parent, key, input, status, String::new());
                if active(status) {
                    self.subagents.background.insert(index);
                    settled = false;
                } else {
                    self.subagents.background.remove(&index);
                }
            }
            if settled {
                self.subagents.runs.remove(id);
            }
        }
        self.subagents.snapshot = snapshot;
    }
}
