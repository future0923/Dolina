use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Bounded, copyable wire identifier. No leaked strings or plugin-controlled paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Identifier([u8; 32]);
impl Identifier {
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0)
            .expect("ASCII identifier")
            .trim_end_matches('\0')
    }
}
impl TryFrom<String> for Identifier {
    type Error = String;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.len() > 32
            || !s.starts_with(|c: char| c.is_ascii_lowercase())
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || matches!(s.as_str(), "constructor" | "prototype")
        {
            return Err("无效事项标识".into());
        }
        let mut bytes = [0; 32];
        bytes[..s.len()].copy_from_slice(s.as_bytes());
        Ok(Self(bytes))
    }
}
impl From<Identifier> for String {
    fn from(id: Identifier) -> Self {
        id.as_str().to_owned()
    }
}

pub const API: &str = "1.5";
pub const MAX_IMAGES: usize = 4;
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Bug,
    Task,
    Story,
    #[serde(untagged)]
    Custom(Identifier),
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self { Self::Bug => "Bug", Self::Task => "任务", Self::Story => "需求", Self::Custom(_) => "事项" }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Resolve {
    #[serde(default)]
    pub builds: Vec<(String, String)>,
    #[serde(default)]
    pub assigned_to: String,
    #[serde(default)]
    pub build: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub kind: Kind,
    #[serde(default,rename="kindLabel",skip_serializing_if="String::is_empty")]
    pub kind_label: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub fields: Vec<(String, String)>,
    #[serde(default)]
    pub sections: Vec<(String, String)>,
    #[serde(default)]
    pub history: Vec<String>,
    #[serde(default)]
    pub path: String,
    pub resolve: Option<Resolve>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<Screenshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screenshot {
    pub id: String,
    pub name: String,
}

impl Task {
    pub fn label(&self) -> String {
        format!("{} {}", if self.kind_label.is_empty() { self.kind.label() } else { &self.kind_label }, self.id)
    }

    fn valid(&self) -> bool {
        self.kind_label.is_empty() && super::ui::valid_id(&self.id) && !self.title.trim().is_empty()
            && self.title.len() <= 512 && self.status.len() <= 96
            && self.updated.len() <= 96 && self.severity.len() <= 96 && self.path.len() <= 2048
            && self.fields.len() <= 12 && self.sections.len() <= 12 && self.history.len() <= 30
            && self.fields.iter().chain(&self.sections).all(|(key, value)| key.len() <= 96 && value.len() <= 8192)
            && self.history.iter().all(|entry| entry.len() <= 1024)
            && self.screenshots.len() <= MAX_IMAGES && {
                let mut ids = std::collections::BTreeSet::new();
                self.screenshots.iter().all(|image| super::ui::valid_id(&image.id) && ids.insert(&image.id)
                    && !image.name.trim().is_empty() && image.name.len() <= 160
                    && !image.name.chars().any(char::is_control))
            }
            && self.resolve.as_ref().is_none_or(|resolve| self.kind == Kind::Bug && resolve.assigned_to.len() <= 128 && resolve.build.len() <= 128
                && resolve.builds.len() <= 100 && resolve.builds.iter().all(|(id, title)| !id.is_empty() && id.len() <= 32 && title.len() <= 128))
    }
}

pub fn decode_list(value: Value) -> Result<Vec<Task>, String> {
    if value.to_string().len() > 512 * 1024 { return Err("事项列表过大".into()); }
    let list: Vec<Task> = serde_json::from_value(value).map_err(|_| "事项列表格式无效")?;
    let mut ids = std::collections::HashSet::new();
    if list.len() > 300 || !list.iter().all(|task| task.valid() && ids.insert((task.kind, &task.id))) {
        return Err("事项字段无效、重复或超出限制".into());
    }
    Ok(list)
}

pub fn decode_detail(value: Value, kind: Kind, id: &str) -> Result<Task, String> {
    if value.to_string().len() > 128 * 1024 { return Err("事项详情过大".into()); }
    let task: Task = serde_json::from_value(value).map_err(|_| "事项详情格式无效")?;
    if task.kind != kind || task.id != id || !task.valid() { return Err("事项详情不匹配".into()); }
    Ok(task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn task_list_and_detail_validate_identity_and_bounds() {
        let issue = json!({"id":"4812", "kind":"bug", "title":"超时", "status":"激活", "resolve":{"assignedTo":"qa"}});
        assert!(decode_list(json!([issue.clone()])).is_ok());
        assert!(decode_list(json!([issue.clone(), issue.clone()])).is_err());
        assert!(decode_detail(issue.clone(), Kind::Story, "4812").is_err());
        assert!(decode_detail(issue.clone(), Kind::Bug, "4790").is_err());
        assert!(decode_detail(issue.clone(), Kind::Bug, "4812").is_ok());
        let mut large = issue;
        large["sections"] = json!([["重现步骤", "a".repeat(8193)]]);
        assert!(decode_detail(large, Kind::Bug, "4812").is_err());
    }
}
