//! M4 surface protocol. Workers supply semantic data;
//! hosts own the presentation, navigation, focus, and action dispatch.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub const API: &str = "1.4";
pub const MAX_VIEWS: usize = 8;
pub const MAX_STATUS_ITEMS: usize = 4;
pub const MAX_TREE_BYTES: usize = 256 * 1024;
pub const MAX_NODES: usize = 2000;
const MAX_DEPTH: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub id: String,
    pub title: String,
    pub surface: Surface,
    #[serde(default, rename = "taskSource", skip_serializing_if = "Option::is_none")]
    pub task_source: Option<String>,
    #[serde(default, rename = "taskMcp", skip_serializing_if = "Option::is_none")]
    pub task_mcp: Option<crate::composer::TaskMcp>,
    #[serde(default, rename = "taskConnection", skip_serializing_if = "Option::is_none")]
    pub task_connection: Option<TaskConnection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskConnection {
    SharedPassword,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Surface {
    SidebarPage,
    TaskSource,
    ComposerButton,
    ComposerSource,
}

impl Surface {
    pub fn composer(self) -> bool {
        matches!(self, Self::ComposerButton | Self::ComposerSource)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Neutral,
    Success,
    Warning,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatusItem {
    pub id: String,
    pub title: String,
    pub view: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatusValue {
    pub text: String,
    pub tone: Tone,
    pub detail: Option<String>,
}

pub fn validate_status_items(items: &[StatusItem], views: &[View]) -> Result<(), String> {
    if items.len() > MAX_STATUS_ITEMS { return Err("底栏状态项超过 4 个".into()); }
    let mut ids = BTreeSet::new();
    for item in items {
        if !valid_id(&item.id) || !ids.insert(&item.id) || !views.iter().any(|view| view.id == item.view) {
            return Err("状态项 ID 无效或重复，或者关联页面未声明".into());
        }
        text(Some(&Value::String(item.title.clone())), "状态项标题", 32, false)?;
    }
    Ok(())
}

impl StatusValue {
    pub fn decode(value: Value) -> Result<Option<Self>, String> {
        if value.is_null() { return Ok(None); }
        if serde_json::to_vec(&value).map_err(|error| error.to_string())?.len() > 4096 {
            return Err("状态项负载超过 4 KiB".into());
        }
        let snapshot: Self = serde_json::from_value(value).map_err(|error| error.to_string())?;
        text(Some(&Value::String(snapshot.text.clone())), "状态正文", 32, false)?;
        if let Some(detail) = &snapshot.detail {
            text(Some(&Value::String(detail.clone())), "状态详情", 120, false)?;
        }
        Ok(Some(snapshot))
    }
}

#[cfg(test)]
#[test]
fn status_is_typed_bounded_and_has_no_action() {
    use serde_json::json;
    assert_eq!(StatusValue::decode(Value::Null).unwrap(), None);
    assert!(StatusValue::decode(json!({"text":"通过","tone":"success"})).unwrap().is_some());
    for value in [
        json!({"text":"通过","tone":"unknown"}),
        json!({"text":"通过","tone":"success","url":"https://example.invalid"}),
        json!({"text":"通过","tone":"success","action":"build"}),
        json!({"text":"通过","tone":"success","detail":"a".repeat(121)}),
        json!({"text":"亮".repeat(33),"tone":"success"}),
    ] { assert!(StatusValue::decode(value).is_err()); }
    let view = View { id: "build".into(), title: "构建状态".into(), surface: Surface::SidebarPage, task_source: None, task_mcp: None, task_connection: None };
    let item = StatusItem { id: "summary".into(), title: "构建".into(), view: "build".into() };
    assert!(validate_status_items(std::slice::from_ref(&item), &[]).is_err());
    assert!(validate_status_items(&[item.clone(), item.clone()], std::slice::from_ref(&view)).is_err());
    assert!(validate_status_items(&[item], &[view]).is_ok());
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Node {
    Stack {
        children: Vec<Node>,
    },
    Row {
        children: Vec<Node>,
    },
    Heading {
        text: String,
    },
    Text {
        text: String,
    },
    Quote {
        text: String,
    },
    Badge {
        text: String,
        tone: Tone,
    },
    Button {
        text: String,
        action: String,
        disabled: bool,
    },
    List {
        items: Vec<Node>,
    },
    ListItem {
        title: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        badge: Option<String>,
    },
    KeyValue {
        label: String,
        value: String,
    },
    EmptyState {
        title: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Callout {
        text: String,
        tone: Tone,
    },
    Progress {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<u32>,
        max: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Unknown nodes remain inert; their attributes and children are discarded.
    Unsupported {
        component: String,
    },
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'-')
}

pub fn validate_views(views: &[View]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    if views.len() > MAX_VIEWS {
        return Err("插件页超过 8 个".into());
    }
    for view in views {
        if !valid_id(&view.id) || !seen.insert(&view.id) {
            return Err("插件页 ID 无效或重复".into());
        }
        text(
            Some(&Value::String(view.title.clone())),
            "页面标题",
            64,
            false,
        )?;
    }
    Ok(())
}

/// Type-checked render result and the exact set of enabled actions it exposed.
#[derive(Debug, Serialize)]
pub struct Tree {
    pub root: Node,
    pub actions: BTreeSet<String>,
    pub unsupported: usize,
}

impl Tree {
    pub fn decode(value: &Value) -> Result<Self, String> {
        if serde_json::to_vec(value).map_err(|e| e.to_string())?.len() > MAX_TREE_BYTES {
            return Err("组件树超过 256 KiB".into());
        }
        let mut budget = Budget::default();
        let root = read(value, 1, &mut budget)?;
        Ok(Self {
            root,
            actions: budget.enabled,
            unsupported: budget.unsupported,
        })
    }

    pub fn authorize_action(&self, action: &str) -> Result<(), String> {
        if self.actions.contains(action) {
            Ok(())
        } else {
            Err("动作未在当前组件树中启用".into())
        }
    }
}

#[derive(Default)]
struct Budget {
    nodes: usize,
    unsupported: usize,
    all_actions: BTreeSet<String>,
    ids: BTreeSet<String>,
    enabled: BTreeSet<String>,
}

fn text(
    value: Option<&Value>,
    field: &str,
    limit: usize,
    multiline: bool,
) -> Result<String, String> {
    let value = value
        .and_then(Value::as_str)
        .ok_or_else(|| format!("组件字段 {field} 必须为文本"))?;
    if value.trim().is_empty()
        || value.chars().count() > limit
        || value
            .chars()
            .any(|ch| ch.is_control() && !(multiline && ch == '\n'))
    {
        return Err(format!("组件字段 {field} 为空、过长或含控制字符"));
    }
    Ok(value.to_owned())
}

fn fields(object: &Map<String, Value>, names: &[&str]) -> Result<(), String> {
    if object
        .keys()
        .any(|key| key != "type" && !names.contains(&key.as_str()))
    {
        return Err("组件含有不支持的属性".into());
    }
    Ok(())
}

fn children(
    object: &Map<String, Value>,
    key: &str,
    depth: usize,
    budget: &mut Budget,
) -> Result<Vec<Node>, String> {
    let values = object
        .get(key)
        .and_then(Value::as_array)
        .ok_or("容器组件必须提供子项列表")?;
    if values.len() > MAX_NODES {
        return Err("组件树超过节点限制".into());
    }
    values
        .iter()
        .map(|value| read(value, depth + 1, budget))
        .collect()
}

fn read(value: &Value, depth: usize, budget: &mut Budget) -> Result<Node, String> {
    budget.nodes += 1;
    if budget.nodes > MAX_NODES || depth > MAX_DEPTH {
        return Err("组件树超过层数或节点限制".into());
    }
    let o = value.as_object().ok_or("组件节点必须为对象")?;
    let kind = text(o.get("type"), "type", 64, false)?;
    if !valid_id(&kind) {
        return Err("组件类型格式无效".into());
    }
    let t = |key, max| text(o.get(key), key, max, false);
    let optional = |key, max| {
        o.get(key)
            .map(|v| text(Some(v), key, max, false))
            .transpose()
    };
    let tone = || {
        o.get("tone").map_or(Ok(Tone::Neutral), |v| {
            serde_json::from_value(v.clone()).map_err(|_| "组件色调无效".to_owned())
        })
    };
    Ok(match kind.as_str() {
        "stack" => {
            fields(o, &["children"])?;
            Node::Stack {
                children: children(o, "children", depth, budget)?,
            }
        }
        "row" => {
            fields(o, &["children"])?;
            Node::Row {
                children: children(o, "children", depth, budget)?,
            }
        }
        "list" => {
            fields(o, &["items"])?;
            Node::List {
                items: children(o, "items", depth, budget)?,
            }
        }
        "heading" => {
            fields(o, &["text"])?;
            Node::Heading {
                text: t("text", 120)?,
            }
        }
        "text" => {
            fields(o, &["text"])?;
            Node::Text {
                text: text(o.get("text"), "text", 4096, true)?,
            }
        }
        "quote" => {
            fields(o, &["text"])?;
            Node::Quote { text: text(o.get("text"), "text", 4096, true)? }
        }
        "badge" => {
            fields(o, &["text", "tone"])?;
            Node::Badge {
                text: t("text", 64)?,
                tone: tone()?,
            }
        }
        "callout" => {
            fields(o, &["text", "tone"])?;
            Node::Callout {
                text: text(o.get("text"), "text", 1200, true)?,
                tone: tone()?,
            }
        }
        "keyValue" => {
            fields(o, &["label", "value"])?;
            Node::KeyValue {
                label: t("label", 64)?,
                value: t("value", 256)?,
            }
        }
        "listItem" => {
            fields(o, &["title", "detail", "badge"])?;
            Node::ListItem {
                title: t("title", 120)?,
                detail: optional("detail", 240)?,
                badge: optional("badge", 48)?,
            }
        }
        "emptyState" => {
            fields(o, &["title", "detail"])?;
            Node::EmptyState {
                title: t("title", 120)?,
                detail: optional("detail", 240)?,
            }
        }
        "progress" => {
            fields(o, &["id", "value", "max", "label"])?;
            let id = t("id", 64)?;
            if !valid_id(&id) || !budget.ids.insert(id.clone()) {
                return Err("进度条 ID 无效或重复".into());
            }
            let number = |key: &str| o.get(key).map(|n| {
                n.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("进度必须为非负整数")
            }).transpose();
            let max = number("max")?.unwrap_or(100);
            let value = number("value")?;
            if max == 0 || value.is_some_and(|n| n > max) {
                return Err("进度超出范围".into());
            }
            Node::Progress { id, value, max, label: optional("label", 120)? }
        }
        "button" => {
            fields(o, &["text", "action", "disabled"])?;
            let action = t("action", 64)?;
            if !valid_id(&action) || !budget.all_actions.insert(action.clone()) {
                return Err("组件动作 ID 无效或重复".into());
            }
            let disabled = o
                .get("disabled")
                .map(|v| v.as_bool().ok_or("按钮 disabled 必须为布尔值"))
                .transpose()?
                .unwrap_or(false);
            if !disabled {
                budget.enabled.insert(action.clone());
            }
            Node::Button {
                text: t("text", 64)?,
                action,
                disabled,
            }
        }
        _ => {
            budget.unsupported += 1;
            Node::Unsupported { component: kind }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_and_disabled_components_cannot_dispatch_actions() {
        let tree = Tree::decode(&json!({"type":"stack","children":[
            {"type":"future","children":[{"type":"button","text":"X","action":"hidden"}]},
            {"type":"button","text":"No","action":"blocked","disabled":true},
            {"type":"button","text":"Run","action":"refresh"}
        ]}))
        .unwrap();
        assert_eq!(tree.unsupported, 1);
        assert!(tree.authorize_action("hidden").is_err());
        assert!(tree.authorize_action("blocked").is_err());
        assert!(tree.authorize_action("refresh").is_ok());
    }

    #[test]
    fn denies_renderer_escape_and_tree_overflow() {
        assert!(Tree::decode(&json!({"type":"button","text":"Bad","action":"go","href":"https://example.invalid"})).is_err());
        let duplicate = json!({"type":"button","text":"Run","action":"go"});
        assert!(
            Tree::decode(&json!({"type":"row","children":[duplicate.clone(),duplicate]})).is_err()
        );
        let mut deep = json!({"type":"text","text":"leaf"});
        for _ in 0..MAX_DEPTH {
            deep = json!({"type":"row","children":[deep]});
        }
        assert!(Tree::decode(&deep).is_err());
        assert!(
            Tree::decode(
                &json!({"type":"row","children":vec![json!({"type":"text","text":"x"});MAX_NODES]})
            )
            .is_err()
        );
        assert!(Tree::decode(&json!({"type":"text","text":"x".repeat(MAX_TREE_BYTES)})).is_err());
    }
}
