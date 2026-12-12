//! Worker API 1.7: the system sandbox's `network` and `process` permissions,
//! and the extension points for commit messages, reviews, handoffs and
//! automations. Each hangs on a built-in plugin and hides when it is off.

use serde::{Deserialize, Serialize};

use crate::{Capability, Contributions};

pub const API: &str = "1.7";
/// One call to any of these points.
pub const LIMIT_SECONDS: u64 = 30;
pub const MAX_PROVIDERS: usize = 4;
pub const MAX_COMMENTS: usize = 100;
pub const MIN_MINUTES: u32 = 5;
/// The staged diff handed to `commitMessage.generate` and `review.run`.
pub const MAX_DIFF: usize = 64 * 1024;
/// The agent's last reply handed to `automation.after`.
pub const MAX_REPLY: usize = 16 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CommitMessage {
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HandoffTarget {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    pub id: String,
    pub title: String,
    pub minutes: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Severity { Error, Warning, Info }

impl Severity {
    pub const fn label(self) -> &'static str {
        match self { Self::Error => "问题", Self::Warning => "建议", Self::Info => "提示" }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Comment {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub severity: Severity,
    pub text: String,
}

/// What `review.run` returns.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub comments: Vec<Comment>,
}

/// What `handoff.send` returns.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sent {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// What `automation.check` returns.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub fire: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn id(value: &str) -> bool {
    (1..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn title(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

fn unique<'a>(ids: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    ids.into_iter().all(|value| id(value) && seen.insert(value))
}

/// Whether the manifest uses any of these points.
pub fn used(contributes: &Contributions) -> bool {
    contributes.commit_message.is_some() || !contributes.review_providers.is_empty() || !contributes.handoff_targets.is_empty()
        || !contributes.automation_actions.is_empty() || !contributes.automation_triggers.is_empty()
}

/// Limits the schema can't express, and the permissions each point needs.
pub fn validate(contributes: &Contributions, capabilities: &std::collections::BTreeSet<Capability>) -> Result<(), String> {
    if let Some(commit) = &contributes.commit_message && !title(&commit.title, 64) {
        return Err("commitMessage 的 title 无效".into());
    }
    let lists = [
        ("reviewProviders", contributes.review_providers.iter().map(|item| (item.id.as_str(), item.title.as_str())).collect::<Vec<_>>()),
        ("handoffTargets", contributes.handoff_targets.iter().map(|item| (item.id.as_str(), item.title.as_str())).collect()),
        ("automationActions", contributes.automation_actions.iter().map(|item| (item.id.as_str(), item.title.as_str())).collect()),
        ("automationTriggers", contributes.automation_triggers.iter().map(|item| (item.id.as_str(), item.title.as_str())).collect()),
    ];
    for (name, items) in lists {
        if items.len() > MAX_PROVIDERS || !unique(items.iter().map(|(id, _)| *id)) || items.iter().any(|(_, text)| !title(text, 64)) {
            return Err(format!("{name} 的 ID 或标题无效、重复或超过 {MAX_PROVIDERS} 项"));
        }
    }
    if contributes.handoff_targets.iter().any(|target| target.description.chars().count() > 120 || target.description.chars().any(char::is_control)) {
        return Err("handoffTargets 的 description 超过 120 字".into());
    }
    if contributes.automation_triggers.iter().any(|trigger| trigger.minutes < MIN_MINUTES || trigger.minutes > 24 * 60) {
        return Err(format!("automationTriggers 的 minutes 须在 {MIN_MINUTES}–1440 之间"));
    }
    if (contributes.commit_message.is_some() || !contributes.review_providers.is_empty()) && !capabilities.contains(&Capability::ChangesRead) {
        return Err("commitMessage、reviewProviders 需要声明 changes:read 权限".into());
    }
    if !contributes.automation_actions.is_empty() && !capabilities.contains(&Capability::AutomationRead) {
        return Err("automationActions 需要声明 automation:read 权限".into());
    }
    Ok(())
}

/// Bounds and cleans what `review.run` returned.
pub fn review(value: serde_json::Value) -> Result<Vec<Comment>, String> {
    let review: Review = serde_json::from_value(value).map_err(|error| format!("审查结果格式不对：{error}"))?;
    if review.comments.len() > MAX_COMMENTS { return Err(format!("审查意见超过 {MAX_COMMENTS} 条")); }
    if review.comments.iter().any(|comment| comment.path.is_empty() || comment.path.len() > 512 || comment.text.trim().is_empty() || comment.text.chars().count() > 2000) {
        return Err("审查意见缺少路径或内容".into());
    }
    Ok(review.comments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn contributes(value: serde_json::Value) -> Contributions {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn points_need_their_permissions_and_limits() {
        let none = std::collections::BTreeSet::new();
        let changes = [Capability::ChangesRead].into_iter().collect();
        let commit = contributes(json!({"commitMessage":{"title":"按团队规范生成"}}));
        assert!(validate(&commit, &none).unwrap_err().contains("changes:read"));
        assert!(validate(&commit, &changes).is_ok());
        let five = contributes(json!({"handoffTargets":(0..5).map(|n| json!({"id":format!("t{n}"),"title":"x"})).collect::<Vec<_>>()}));
        assert!(validate(&five, &none).is_err());
        let duplicate = contributes(json!({"reviewProviders":[{"id":"a","title":"x"},{"id":"a","title":"y"}]}));
        assert!(validate(&duplicate, &changes).is_err());
        let fast = contributes(json!({"automationTriggers":[{"id":"ci","title":"构建失败","minutes":4}]}));
        assert!(validate(&fast, &none).unwrap_err().contains("minutes"));
        let actions = contributes(json!({"automationActions":[{"id":"notify","title":"发到群里"}]}));
        assert!(validate(&actions, &none).unwrap_err().contains("automation:read"));
        assert!(validate(&actions, &[Capability::AutomationRead].into_iter().collect()).is_ok());
        assert!(used(&actions) && !used(&Contributions::default()));
    }

    #[test]
    fn review_results_are_bounded() {
        let one = json!({"path":"src/a.rs","line":3,"severity":"warning","text":"少了测试"});
        assert_eq!(review(json!({"comments":[one.clone()]})).unwrap()[0].severity, Severity::Warning);
        assert!(review(json!({"comments":vec![one; 101]})).unwrap_err().contains("100"));
        assert!(review(json!({"comments":[{"path":"a","severity":"fatal","text":"x"}]})).is_err());
    }
}
