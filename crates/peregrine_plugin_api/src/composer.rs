use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

use crate::ui::{Surface, View};

pub const API: &str = "1.6";
pub const MAX_IMAGE: usize = 2 * 1024 * 1024;
pub const MAX_FILE: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskMcp {
    pub server: String,
    pub routes: Vec<TaskRoute>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskRoute {
    pub kind: crate::tasks::Kind,
    pub list: String,
    pub detail: String,
    pub id_param: String,
}

pub fn validate(views: &[View]) -> Result<(), String> {
    for view in views {
        if let Some(task) = &view.task {
            if view.task_connection != Some(crate::ui::TaskConnection::SharedPassword) {
                return Err("task 声明要求 sharedPassword 任务来源".into());
            }
            task.validate()?;
        }
        if view.task_connection.is_some() && view.surface != Surface::TaskSource {
            return Err("taskConnection 只能声明在任务来源上".into());
        }
        if let Some(source) = &view.task_source
            && (view.surface != Surface::ComposerSource
                || !views.iter().any(|candidate| candidate.id == *source && candidate.surface == Surface::TaskSource))
        {
            return Err("输入框入口只能关联同一插件的任务来源".into());
        }
        if let Some(mcp) = &view.task_mcp {
            let mut kinds = std::collections::HashSet::new();
            let spec=views.iter().find(|v|Some(&v.id)==view.task_source.as_ref()).and_then(|v|v.task.as_ref());
            if view.task_source.is_none() || !crate::ui::valid_id(&mcp.server)
                || mcp.routes.is_empty() || mcp.routes.len() > 16
                || mcp.routes.iter().any(|route| !kinds.insert(route.kind)
                    || spec.map_or(matches!(route.kind,crate::tasks::Kind::Custom(_)),|s|s.item(route.kind).is_none())
                    || !crate::ui::valid_id(&route.list) || !crate::ui::valid_id(&route.detail)
                    || !crate::ui::valid_id(&route.id_param) || route.list == route.detail)
            {
                return Err("只读 MCP 任务来源映射无效".into());
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
}

pub fn choices(value: Value) -> Result<Vec<Choice>, String> {
    let choices: Vec<Choice> = serde_json::from_value(value).map_err(|_| "来源列表格式无效")?;
    let mut seen = BTreeSet::new();
    if choices.len() > 100 || choices.iter().any(|choice| !crate::ui::valid_id(&choice.id)
        || !seen.insert(&choice.id) || !label(&choice.title, 256)
        || choice.detail.len() > 256 || choice.detail.chars().any(char::is_control))
    {
        return Err("来源选项无效、重复或超出限制".into());
    }
    Ok(choices)
}

fn label(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Content {
    Text { text: String },
    Image { name: String, data: String },
    File { name: String, data: String },
}

impl Content {
    pub fn decode(value: Value) -> Result<Option<Self>, String> {
        if value.is_null() { return Ok(None); }
        let content = serde_json::from_value(value).map_err(|_| "草稿内容格式无效")?;
        let valid = match &content {
            Self::Text { text } => !text.trim().is_empty() && text.len() <= 8192
                && !text.chars().any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t')),
            Self::Image { name, data } | Self::File { name, data } => label(name, 120)
                && !name.contains(['/', '\\', ':']) && !name.starts_with('.')
                && !data.is_empty() && data.len() <= MAX_FILE.div_ceil(3) * 4,
        };
        if !valid { return Err("草稿内容无效或超出限制".into()); }
        Ok(Some(content))
    }
}

#[cfg(test)]
#[test]
fn rejects_paths_and_duplicate_choices() {
    use serde_json::json;
    assert!(Content::decode(json!({"kind":"file","name":"../escape","data":"eA=="})).is_err());
    assert!(Content::decode(json!({"kind":"text","text":"有效文字"})).is_ok());
    assert!(Content::decode(json!({"kind":"text","text":"a".repeat(8193)})).is_err());
    assert!(choices(json!([{"id":"same","title":"A"},{"id":"same","title":"B"}])).is_err());
}
