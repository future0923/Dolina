use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

use crate::ui::{Tree, View, valid_id};

pub const MAX_BLOCKS: usize = 4;
pub const MAX_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Block {
    pub id: String,
    pub view: String,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnEnd {
    pub agent: String,
    pub turn: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Content {
    pub text: String,
    pub tree: Value,
}

pub fn validate(blocks: &[Block], views: &[View]) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    if blocks.len() > MAX_BLOCKS || blocks.iter().any(|block| {
        !valid_id(&block.id) || !ids.insert(&block.id)
            || !views.iter().any(|view| view.id == block.view)
            || block.title.trim().is_empty() || block.title.chars().count() > 64
            || block.title.chars().any(char::is_control)
    }) {
        return Err("消息卡片重复、超限或未关联已声明的页面".into());
    }
    Ok(())
}

impl Content {
    pub fn decode(value: Value) -> Result<Option<Self>, String> {
        if value.is_null() { return Ok(None); }
        if value.to_string().len() > MAX_BYTES { return Err("消息卡片超过 32 KiB".into()); }
        let content: Self = serde_json::from_value(value).map_err(|_| "无效的消息卡片")?;
        if content.text.trim().is_empty() || content.text.len() > 4096
            || content.text.chars().any(|ch| ch.is_control() && ch != '\n')
        {
            return Err("消息卡片缺少可用的纯文本快照".into());
        }
        Tree::decode(&content.tree)?;
        Ok(Some(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn card_snapshots_and_actions_use_the_tree_validation() {
        let payload = |tree| json!({"text":"快照","tree":tree});
        assert!(Content::decode(payload(json!({"type":"quote","text":"多行\n内容"}))).unwrap().is_some());
        assert!(Content::decode(payload(json!({"type":"text","text":"文字","href":"https://invalid"}))).is_err());
        assert!(Content::decode(json!({"text":"","tree":{"type":"text","text":"内容"}})).is_err());
        let duplicate = json!({"type":"row","children":[
            {"type":"button","text":"甲","action":"one"},
            {"type":"button","text":"乙","action":"one"}]});
        assert!(Content::decode(payload(duplicate)).is_err());
    }
}
