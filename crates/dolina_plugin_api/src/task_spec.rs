//! Worker 1.8 and 1.9 task source presentation and writeback restrictions.
use crate::tasks::{Identifier, Kind};
pub const EXTENDED_API: &str = "1.9";
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
pub const API: &str = "1.8";

/// Old manifests gate writes through the connection's switch and item ID.
/// Only an explicit declaration can opt into per-action confirmation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WriteAuthorization {
    #[default]
    #[serde(skip)]
    Connection,
    #[serde(rename = "perAction")]
    PerAction,
}

impl WriteAuthorization {
    fn legacy(&self) -> bool {
        *self == Self::Connection
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    #[serde(
        default,
        rename = "reuseSession",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub reuse_session: bool,
    #[serde(
        default,
        rename = "writeAuthorization",
        skip_serializing_if = "WriteAuthorization::legacy"
    )]
    pub write_authorization: WriteAuthorization,
    pub connection: Vec<Field>,
    pub kinds: Vec<Item>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<Action>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<Resolution>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub help: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub numeric: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: Kind,
    pub label: String,
    pub aliases: Vec<String>,
    #[serde(default)]
    pub prompt: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub id: String,
    pub label: String,
    pub kinds: Vec<Kind>,
    #[serde(default)]
    pub statuses: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Resolution {
    pub choices: Vec<(String, String)>,
    pub default: String,
    pub build: String,
    pub build_label: String,
    pub duplicate_label: String,
}

impl Field {
    pub fn core(&self) -> bool {
        matches!(
            self.id.as_str(),
            "url" | "account" | "secret" | "allowWrite" | "writeBug" | "writeId"
        )
    }
    pub fn validate_value(&self, value: &str, complete: bool) -> Result<(), String> {
        if complete && self.required && value.trim().is_empty()
            || value.len() > 512
            || value.chars().any(char::is_control)
            || self.numeric && !value.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("请检查「{}」", self.label));
        }
        Ok(())
    }
}
impl Spec {
    pub fn confirm_each(&self) -> bool {
        self.write_authorization == WriteAuthorization::PerAction
    }
    pub fn extended(&self) -> bool {
        self.reuse_session
            || self.confirm_each()
            || self
                .connection
                .iter()
                .any(|f| !f.core() || f.id == "writeId" || f.required || f.numeric)
            || self.kinds.iter().any(|k| matches!(k.id, Kind::Custom(_)))
            || self.operations.iter().any(|a| {
                !a.fields.is_empty() || !matches!(a.id.as_str(), "activate" | "comment" | "resolve")
            })
    }
    pub fn extra(&self) -> impl Iterator<Item = &Field> {
        self.connection.iter().filter(|f| !f.core())
    }

    pub fn field(&self, id: &str) -> Option<&Field> {
        self.connection.iter().find(|field| field.id == id)
    }
    pub fn item(&self, id: Kind) -> Option<&Item> {
        self.kinds.iter().find(|kind| kind.id == id)
    }
    pub fn action(&self, id: &str, kind: Kind, status: &str) -> Option<&Action> {
        self.operations.iter().find(|op| {
            op.id == id
                && op.kinds.contains(&kind)
                && (op.statuses.is_empty() || op.statuses.iter().any(|value| value == status))
        })
    }
    pub fn validate(&self) -> Result<(), String> {
        let valid = |s: &str, n: usize| {
            !s.trim().is_empty() && s.chars().count() <= n && !s.chars().any(char::is_control)
        };
        let mut ids = HashSet::new();
        let mut aliases = HashSet::new();
        if self.kinds.is_empty()
            || self.kinds.len() > 16
            || self.kinds.iter().any(|item| {
                !ids.insert(item.id)
                    || !valid(&item.label, 32)
                    || item.prompt.len() > 1024
                    || item.aliases.is_empty()
                    || item.aliases.len() > 16
                    || item.aliases.iter().any(|a| {
                        !valid(a, 32) || a.trim() != a || !aliases.insert(a.to_lowercase())
                    })
            })
        {
            return Err("事项类型或编号前缀无效或重复".into());
        }
        let mut fields = HashSet::new();
        let bad = |f: &Field| {
            Identifier::try_from(f.id.clone()).is_err()
                || !valid(&f.label, 64)
                || matches!(
                    f.id.to_ascii_lowercase().as_str(),
                    "password"
                        | "token"
                        | "cookie"
                        | "authorization"
                        | "apikey"
                        | "accesstoken"
                        | "refreshtoken"
                )
                || f.placeholder.len() > 512
                || f.help.len() > 1024
        };
        if self.connection.len() > 13
            || self.connection.iter().any(|field| {
                bad(field)
                    || !fields.insert(&field.id)
                    || field.core() && (field.required || field.numeric)
            })
            || self.extra().count() > 8
            || ["url", "account", "secret"]
                .iter()
                .any(|id| self.field(id).is_none())
        {
            return Err("连接字段无效".into());
        }
        let switch = self.field("allowWrite").is_some();
        let limits = ["writeId", "writeBug"]
            .iter()
            .filter(|id| self.field(id).is_some())
            .count();
        if self.confirm_each() {
            if self.operations.is_empty() || switch || limits != 0 {
                return Err("逐次确认需要声明写回操作，连接表单不能包含写回开关或编号限制".into());
            }
        } else if switch == self.operations.is_empty() || limits != usize::from(switch) {
            return Err("连接授权的写回操作需要一个开关和一个编号限制".into());
        }
        let mut actions = HashSet::new();
        if self.operations.len() > 16
            || self.operations.iter().any(|action| {
                Identifier::try_from(action.id.clone()).is_err()
                    || action.fields.len() > 8
                    || action.fields.iter().any(|f| bad(f) || f.core())
                    || action
                        .fields
                        .iter()
                        .map(|f| &f.id)
                        .collect::<HashSet<_>>()
                        .len()
                        != action.fields.len()
                    || action.kinds.iter().collect::<HashSet<_>>().len() != action.kinds.len()
                    || !actions.insert(&action.id)
                    || !valid(&action.label, 32)
                    || action.kinds.is_empty()
                    || action.kinds.len() > ids.len()
                    || action.kinds.iter().any(|k| !ids.contains(k))
                    || action.statuses.len() > 32
                    || action.statuses.iter().any(|s| !valid(s, 64))
            })
        {
            return Err("写回操作无效或引用了未声明的事项类型".into());
        }
        if self.resolve.is_some() != actions.iter().any(|s| s.as_str() == "resolve") {
            return Err("解决操作与选项需要同时声明".into());
        }
        if let Some(r) = &self.resolve {
            let mut keys = HashSet::new();
            if r.choices.is_empty()
                || r.choices.len() > 16
                || !valid(&r.build, 64)
                || !valid(&r.build_label, 64)
                || !valid(&r.duplicate_label, 64)
                || r.choices.iter().any(|(key, label)| {
                    !crate::ui::valid_id(key) || !keys.insert(key) || !valid(label, 64)
                })
                || r.default == "duplicate"
                || !keys.contains(&r.default)
            {
                return Err("解决操作选项或默认值无效".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn draft() -> Value {
        json!({
            "connection": [
                {"id":"url","label":"地址"},
                {"id":"account","label":"账号"},
                {"id":"secret","label":"密码"}
            ],
            "kinds":[{"id":"bug","label":"Bug","aliases":["bug"]}],
            "operations":[{"id":"comment","label":"备注","kinds":["bug"]}]
        })
    }

    fn decode(value: Value) -> Spec {
        serde_json::from_value(value).unwrap()
    }

    fn add_control(value: &mut Value, id: &str) {
        value["connection"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":id,"label":id}));
    }

    #[test]
    fn per_action_requires_extended_api_and_actions_and_forbids_connection_grants() {
        let mut value = draft();
        value["writeAuthorization"] = json!("perAction");
        let spec = decode(value.clone());
        assert!(spec.confirm_each() && spec.extended());
        spec.validate().unwrap();
        assert_eq!(
            serde_json::to_value(spec).unwrap()["writeAuthorization"],
            "perAction"
        );
        for id in ["allowWrite", "writeBug", "writeId"] {
            let mut mixed = value.clone();
            add_control(&mut mixed, id);
            assert!(decode(mixed).validate().is_err());
        }
        for mode in [
            json!("always"),
            json!("connection"),
            json!(true),
            Value::Null,
        ] {
            let mut bad = value.clone();
            bad["writeAuthorization"] = mode;
            assert!(serde_json::from_value::<Spec>(bad).is_err());
        }
        value["operations"] = json!([]);
        assert!(decode(value.clone()).validate().is_err());
        value.as_object_mut().unwrap().remove("operations");
        assert!(decode(value).validate().is_err());
    }

    #[test]
    fn old_manifests_retain_their_connection_controls_or_read_only_mode() {
        let mut value = draft();
        assert!(decode(value.clone()).validate().is_err());
        let mut read_only = value.clone();
        read_only.as_object_mut().unwrap().remove("operations");
        let spec = decode(read_only);
        spec.validate().unwrap();
        assert!(!spec.confirm_each() && !spec.extended());
        assert!(
            serde_json::to_value(&spec)
                .unwrap()
                .get("writeAuthorization")
                .is_none()
        );
        add_control(&mut value, "allowWrite");
        assert!(decode(value.clone()).validate().is_err());
        for id in ["writeBug", "writeId"] {
            let mut limited = value.clone();
            add_control(&mut limited, id);
            let spec = decode(limited);
            spec.validate().unwrap();
            assert!(!spec.confirm_each());
            assert_eq!(spec.extended(), id == "writeId");
        }
        add_control(&mut value, "writeId");
        add_control(&mut value, "writeBug");
        assert!(decode(value).validate().is_err());
    }
}
