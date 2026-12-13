//! A rules envelope around an immutable 0.1 bundle. Rules never modify the
//! original input list or imply an authorization to forward a result.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::{Bundle, Error, Result, Task, valid_id};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Flow {
    pub bundle: Bundle,
    #[serde(default)]
    pub rules: BTreeMap<String, Rule>,
    /// Templates outside the initial graph. Only the host can add them.
    #[serde(default)]
    pub optional: Vec<Task>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rule {
    pub when: Option<Condition>,
    #[serde(default)]
    pub mappings: Vec<Mapping>,
    pub gate: Option<Gate>,
    pub repeat: Option<Repeat>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Condition {
    pub source: String,
    pub field: String,
    pub equals: Scalar,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    Bool(bool),
    Integer(i64),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mapping {
    pub source: String,
    pub field: String,
    pub input: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Gate {
    pub prompt: String,
    pub input: Option<String>,
    pub timeout_seconds: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Repeat {
    pub field: String,
    pub until: Scalar,
    /// Total iterations, including the initial one.
    pub max_rounds: u32,
    /// The name of both the selected result field and next iteration's input.
    pub feedback: Option<String>,
}

impl Flow {
    /// Decode external data strictly. Serde's default struct deserializer also
    /// accepts positional arrays. Preserve omissions but reject those arrays.
    pub fn parse(json: &str) -> Result<Self> {
        let original = strict_json(json)?;
        let flow: Self =
            serde_json::from_value(original.clone()).map_err(|_| Error::Invalid("flow shape"))?;
        flow.validate()?;
        if !same_shape(&original, &serde_json::to_value(&flow)?) {
            return Err(Error::Invalid("flow shape"));
        }
        Ok(flow)
    }

    pub fn validate(&self) -> Result<()> {
        self.bundle.validate()?;
        let base = &self.bundle.workflow;
        if self.optional.len() > self.bundle.team.max_tasks - base.tasks.len() {
            return Err(Error::Invalid("optional task budget"));
        }
        if !self.optional.is_empty() {
            let mut full = self.bundle.clone();
            for task in &self.optional {
                if task
                    .after
                    .iter()
                    .any(|source| !base.tasks.iter().any(|t| &t.id == source))
                {
                    return Err(Error::Invalid("optional dependency"));
                }
                full.workflow.tasks.push(task.clone());
            }
            // Reuse all of the original team's binding, identity, input,
            // deadline and cycle checks on the largest possible expansion.
            full.workflow.finish.after = full
                .workflow
                .tasks
                .iter()
                .filter(|t| {
                    !full
                        .workflow
                        .tasks
                        .iter()
                        .any(|other| other.after.contains(&t.id))
                })
                .map(|t| t.id.clone())
                .collect();
            full.validate()?;
        }
        for (id, rule) in &self.rules {
            let task = base
                .tasks
                .iter()
                .chain(&self.optional)
                .find(|t| &t.id == id)
                .ok_or(Error::Invalid("rule task"))?;
            rule.validate(task, &base.inputs, self.bundle.team.timeout_seconds)?;
        }
        Ok(())
    }
}

impl Rule {
    fn validate(&self, task: &Task, inputs: &[String], timeout: u32) -> Result<()> {
        if self == &Self::default() {
            return Err(Error::Invalid("empty rule"));
        }
        let source = |id: &String, field: &str| {
            if !task.after.contains(id) {
                return Err(Error::Invalid("rule requires a direct dependency"));
            }
            check_field(field)
        };
        let mut added = BTreeSet::new();
        let mut add = |id: &String| {
            if !valid_id(id)
                || inputs.contains(id)
                || !added.insert(id.clone())
                || task.input.len() + added.len() > 32
            {
                return Err(Error::Invalid("derived input"));
            }
            Ok(())
        };
        if let Some(c) = &self.when {
            source(&c.source, &c.field)?;
            c.equals.validate()?;
        }
        for item in &self.mappings {
            source(&item.source, &item.field)?;
            add(&item.input)?;
        }
        if let Some(gate) = &self.gate {
            if gate.prompt.trim().is_empty()
                || gate.prompt.chars().count() > 1200
                || !(1..=timeout).contains(&gate.timeout_seconds)
            {
                return Err(Error::Invalid("human gate"));
            }
            if let Some(id) = &gate.input {
                add(id)?
            }
        }
        if let Some(repeat) = &self.repeat {
            if !(2..=8).contains(&repeat.max_rounds) {
                return Err(Error::Invalid("repeat limit"));
            }
            check_field(&repeat.field)?;
            repeat.until.validate()?;
            if let Some(id) = &repeat.feedback {
                add(id)?
            }
        }
        Ok(())
    }
}

fn check_field(field: &str) -> Result<()> {
    if field.is_empty()
        || field.len() > 64
        || !field
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::Invalid("output field name"));
    }
    Ok(())
}

impl Scalar {
    fn validate(&self) -> Result<()> {
        if let Self::Text(s) = self
            && (s.trim().is_empty() || s.len() > 4096)
        {
            return Err(Error::Invalid("scalar text"));
        }
        Ok(())
    }
}

fn selected(json: &str, field: &str) -> Result<Scalar> {
    check_field(field)?;
    if json.len() > 65536 {
        return Err(Error::Invalid("oversized task result"));
    }
    let mut doc = strict_json(json)?;
    let value = doc
        .as_object_mut()
        .and_then(|obj| obj.remove(field))
        .ok_or(Error::Invalid("missing result field"))?;
    let selected: Scalar =
        serde_json::from_value(value).map_err(|_| Error::Invalid("expected a scalar"))?;
    selected.validate()?;
    Ok(selected)
}

pub(crate) fn matches_field(json: &str, field: &str, expected: &Scalar) -> Result<bool> {
    expected.validate()?;
    let actual = selected(json, field)?;
    if std::mem::discriminant(&actual) != std::mem::discriminant(expected) {
        return Err(Error::Invalid("condition type mismatch"));
    }
    Ok(&actual == expected)
}

pub(crate) fn project_field(json: &str, field: &str) -> Result<String> {
    Ok(match selected(json, field)? {
        Scalar::Text(s) => s,
        Scalar::Bool(b) => b.to_string(),
        Scalar::Integer(i) => i.to_string(),
    })
}

// An object can omit defaulted fields, but every supplied value must have
// exactly the shape it would have when serialized by the matching type.
fn same_shape(actual: &Value, canonical: &Value) -> bool {
    match (actual, canonical) {
        (Value::Object(a), Value::Object(b)) => a
            .iter()
            .all(|(k, v)| b.get(k).is_some_and(|w| same_shape(v, w))),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(v, w)| same_shape(v, w))
        }
        _ => actual == canonical,
    }
}

// Check keys before indexing into a Value. Otherwise duplicate rule IDs or
// model-supplied output fields are silently collapsed by map deserialization.
fn strict_json(json: &str) -> Result<Value> {
    serde_json::from_str::<Unique>(json)
        .map(|u| u.0)
        .map_err(|_| Error::Invalid("malformed or ambiguous JSON"))
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(JsonVisitor)
    }
}

struct JsonVisitor;
impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Unique;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON with unique object keys")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Unique, A::Error> {
        let mut values = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if values.contains_key(&key) {
                return Err(serde::de::Error::custom("duplicate key"));
            }
            values.insert(key, map.next_value::<Unique>()?.0);
        }
        Ok(Unique(Value::Object(values)))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Unique, A::Error> {
        let mut values = Vec::new();
        while let Some(item) = seq.next_element::<Unique>()? {
            values.push(item.0);
        }
        Ok(Unique(Value::Array(values)))
    }
    fn visit_str<E>(self, v: &str) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_bool<E>(self, v: bool) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> std::result::Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_unit<E>(self) -> std::result::Result<Unique, E> {
        Ok(Unique(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn example() -> Flow {
        let mut bundle = Bundle::parse(include_str!(
            "../../../docs/multi-agent/generated-review.json"
        ))
        .unwrap();
        bundle.team.max_tasks = 4;
        let mut next = bundle.workflow.tasks[0].clone();
        next.id = "audit".into();
        next.after = vec!["check-req".into(), "check-tests".into()];
        let rule = Rule {
            when: Some(Condition {
                source: "check-req".into(),
                field: "needsFix".into(),
                equals: Scalar::Bool(true),
            }),
            mappings: vec![Mapping {
                source: "check-tests".into(),
                field: "failedCount".into(),
                input: "failures".into(),
            }],
            gate: Some(Gate {
                prompt: "Confirm scope".into(),
                input: Some("scope".into()),
                timeout_seconds: 60,
            }),
            repeat: Some(Repeat {
                field: "done".into(),
                until: Scalar::Bool(true),
                max_rounds: 2,
                feedback: Some("feedback".into()),
            }),
        };
        Flow {
            bundle,
            optional: vec![next],
            rules: BTreeMap::from([("audit".into(), rule)]),
        }
    }

    #[test]
    fn imports_controls_and_preserves_plain_bundle_format() {
        let flow = example();
        let text = serde_json::to_string(&flow).unwrap();
        assert_eq!(flow, Flow::parse(&text).unwrap());
        let basic = json!({"bundle":flow.bundle});
        let basic = Flow::parse(&basic.to_string()).unwrap();
        assert!(basic.rules.is_empty() && basic.optional.is_empty());
        assert_eq!(basic.bundle, flow.bundle);
        let mut reduced = serde_json::to_value(&flow).unwrap();
        reduced["rules"]["audit"] = json!({"gate":{"prompt":"Proceed?","timeoutSeconds":1}});
        assert!(Flow::parse(&reduced.to_string()).is_ok());
    }

    #[test]
    fn ambiguous_and_non_schema_syntax_is_rejected() {
        let mut data = serde_json::to_value(example()).unwrap();
        let text = data.to_string();
        let duplicate_rule =
            text.replacen(r#""rules":{"audit":"#, r#""rules":{"audit":{},"audit":"#, 1);
        assert_ne!(duplicate_rule, text);
        assert!(Flow::parse(&duplicate_rule).is_err());
        let duplicate_field =
            text.replacen(r#""maxRounds":2"#, r#""maxRounds":1,"maxRounds":2"#, 1);
        assert!(Flow::parse(&duplicate_field).is_err());
        for rule in [
            json!({}),
            json!({"extra":true}),
            json!({"gate":["Approve?",null,5]}),
            json!({"when":{"source":"check-req","field":"x","equals":2.5}}),
        ] {
            data["rules"]["audit"] = rule;
            assert!(Flow::parse(&data.to_string()).is_err());
        }
    }

    #[test]
    fn cannot_route_unknown_or_undeclared_dependencies() {
        let mut f = example();
        f.optional[0].after.pop();
        assert!(f.validate().is_err());
        let mut f = example();
        f.optional[0].after.remove(0);
        assert!(f.validate().is_err());
        let mut f = example();
        let rule = f.rules.remove("audit").unwrap();
        f.rules.insert("unbound".into(), rule);
        assert!(f.validate().is_err());
    }

    #[test]
    fn validate_the_complete_expansion_before_acceptance() {
        let mut f = example();
        f.bundle.team.max_tasks = 2;
        assert!(f.validate().is_err());
        let mut f = example();
        f.optional[0].id = "check-req".into();
        f.rules.clear();
        assert!(f.validate().is_err());
        let mut f = example();
        f.optional[0].agent = "unlisted".into();
        assert!(f.validate().is_err());
        let mut f = example();
        let mut child = f.optional[0].clone();
        child.id = "after-audit".into();
        child.after = vec!["audit".into()];
        f.optional.push(child);
        assert!(f.validate().is_err());
    }

    #[test]
    fn derived_inputs_cannot_shadow_each_other_or_unselected_material() {
        for target in ["failures", "feedback", "tests", "patch", "../new", ""] {
            let mut f = example();
            f.rules
                .get_mut("audit")
                .unwrap()
                .gate
                .as_mut()
                .unwrap()
                .input = Some(target.into());
            assert!(f.validate().is_err(), "{target}");
        }
        let mut f = example();
        let r = f.rules.get_mut("audit").unwrap();
        r.mappings.push(r.mappings[0].clone());
        assert!(f.validate().is_err());
    }

    #[test]
    fn loop_and_gate_bounds_are_checked_in_memory() {
        for rounds in [0, 1, 2, 8, 9, u32::MAX] {
            let mut f = example();
            f.rules
                .get_mut("audit")
                .unwrap()
                .repeat
                .as_mut()
                .unwrap()
                .max_rounds = rounds;
            assert_eq!(f.validate().is_ok(), (2..=8).contains(&rounds));
        }
        for timeout in [0, 601, u32::MAX] {
            let mut f = example();
            f.rules
                .get_mut("audit")
                .unwrap()
                .gate
                .as_mut()
                .unwrap()
                .timeout_seconds = timeout;
            assert!(f.validate().is_err());
        }
        let mut f = example();
        f.rules
            .get_mut("audit")
            .unwrap()
            .gate
            .as_mut()
            .unwrap()
            .prompt = "\t".into();
        assert!(f.validate().is_err());
    }

    #[test]
    fn compare_typed_scalars_and_forward_only_one_field() {
        let payload = r#"{"n":-43,"ok":false,"tag":"this only","other":{"hidden":"private"}}"#;
        assert!(matches_field(payload, "n", &Scalar::Integer(-43)).unwrap());
        assert!(!matches_field(payload, "ok", &Scalar::Bool(true)).unwrap());
        assert!(matches_field(payload, "ok", &Scalar::Text("false".into())).is_err());
        assert_eq!(project_field(payload, "tag").unwrap(), "this only");
        assert_eq!(project_field(payload, "n").unwrap(), "-43");
        assert_eq!(project_field(payload, "ok").unwrap(), "false");
        assert!(project_field(payload, "other.hidden").is_err());
        assert!(project_field(payload, "missing").is_err());
        let full = json!({"n":"a".repeat(4096)});
        assert!(project_field(&full.to_string(), "n").is_ok());
        let long = json!({"n":"a".repeat(4097)});
        assert!(project_field(&long.to_string(), "n").is_err());
    }

    #[test]
    fn reject_ambiguous_keys_and_untyped_values_before_forwarding() {
        for bad in [
            r#"{"n":1,"\u006e":2}"#,
            r#"{"n":1,"other":[{"x":1,"x":2}]}"#,
            r#"{"n":null}"#,
            r#"{"n":{}}"#,
            r#"{"n":[]}"#,
            r#"{"n":0.5}"#,
            r#"{"n":9223372036854775808}"#,
            r#"{"n":""}"#,
            r#"{"n":" "}"#,
            r#"{"n":true} trailing"#,
            r#"1"#,
        ] {
            assert!(project_field(bad, "n").is_err(), "accepted {bad}");
            assert!(matches_field(bad, "n", &Scalar::Bool(false)).is_err());
        }
    }
}
