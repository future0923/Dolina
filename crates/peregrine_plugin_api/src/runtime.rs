//! Runtime requirements are data. A plugin selects a version range only,
//! never an executable, a download URL or arguments to a package manager.
use semver::{Comparator, Op, Version, VersionReq};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error, MapAccess, Visitor},
};
use serde_json::{Value, json};

const LIMIT: usize = 96;
const INVALID: &str = "runtime.node 需要有效的稳定版本范围，例如 >=24 <27、^24 或 24.2.1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NodeRuntime {
    pub node: String,
}

impl<'de> Deserialize<'de> for NodeRuntime {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        // A derived struct would also accept a positional array such as ["24"].
        struct Spec;
        impl<'de> Visitor<'de> for Spec {
            type Value = NodeRuntime;
            fn expecting(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
                fmt.write_str("runtime 对象只能包含 node 版本范围")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut fields: M) -> Result<Self::Value, M::Error> {
                if fields.next_key::<String>()?.as_deref() != Some("node") {
                    return Err(M::Error::missing_field("node"));
                }
                let runtime = NodeRuntime {
                    node: fields.next_value()?,
                };
                if fields.next_key::<String>()?.is_some() {
                    return Err(M::Error::custom("runtime 只能声明一次 node 版本范围"));
                }
                runtime.validate().map_err(M::Error::custom)?;
                Ok(runtime)
            }
        }
        input.deserialize_map(Spec)
    }
}

/// Only omission opts into pre-runtime manifest behavior. Reject an explicit null.
pub fn optional<'de, D: Deserializer<'de>>(input: D) -> Result<Option<NodeRuntime>, D::Error> {
    NodeRuntime::deserialize(input).map(Some)
}

impl NodeRuntime {
    pub fn validate(&self) -> Result<(), String> {
        requirement(&self.node)
            .map(|_| ())
            .ok_or_else(|| INVALID.into())
    }

    pub fn matches(&self, version: &Version) -> bool {
        requirement(&self.node).is_some_and(|req| req.matches(version))
    }
}

// Node declarations use whitespace for intersection; semver accepts commas.
// Bare versions are exact at their specified precision, unlike Cargo's implicit ^.
fn requirement(text: &str) -> Option<VersionReq> {
    if text.len() > LIMIT
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || b" .,<>=^~".contains(&b))
    {
        return None;
    }
    let mut req = VersionReq::STAR;
    let mut minimum = Version::new(0, 0, 0);
    for part in text.split(',') {
        if part.trim().is_empty() {
            return None;
        }
        let mut words = part.split_ascii_whitespace();
        while let Some(word) = words.next() {
            let mut cmp = if matches!(word, "<" | "<=" | ">" | ">=" | "=" | "^" | "~") {
                let number = words.next()?;
                if !number.starts_with(|c: char| c.is_ascii_digit()) {
                    return None;
                }
                Comparator::parse(&format!("{word}{number}")).ok()?
            } else {
                Comparator::parse(word).ok()?
            };
            if word.as_bytes()[0].is_ascii_digit() {
                cmp.op = Op::Exact;
            }
            if req.comparators.len() == 4 || req.comparators.contains(&cmp) {
                return None;
            }

            // Every accepted clause denotes one interval of stable versions.
            // The greatest lower bound must satisfy every clause of the range.
            let mut lower = Version::new(cmp.major, cmp.minor.unwrap_or(0), cmp.patch.unwrap_or(0));
            match cmp.op {
                Op::Less | Op::LessEq => lower = Version::new(0, 0, 0),
                Op::Greater if cmp.minor.is_none() => lower.major = lower.major.checked_add(1)?,
                Op::Greater if cmp.patch.is_none() => lower.minor = lower.minor.checked_add(1)?,
                Op::Greater => lower.patch = lower.patch.checked_add(1)?,
                _ => {}
            }
            minimum = minimum.max(lower);
            req.comparators.push(cmp);
        }
    }
    req.matches(&minimum).then_some(req)
}

pub(crate) fn schema() -> Value {
    let clause = r"(?:(?:[<>]=?|[=^~]) *)?(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){0,2}";
    json!({
        "type": "object", "additionalProperties": false, "required": ["node"], "properties": {
            "node": {
                "type":"string", "minLength":1, "maxLength":LIMIT,
                "pattern": format!(r"^ *{clause}(?:(?: +| *, *){clause}){{0,3}} *$"),
                "description":"Stable Node versions, e.g. >=24 <27 or ^24.2. A bare version pins the specified components. The host also rejects duplicate clauses and empty intersections."
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkerManifest;

    fn spec(node: &str) -> NodeRuntime {
        NodeRuntime { node: node.into() }
    }

    #[test]
    fn stable_version_intersections_preserve_declared_precision() {
        for (node, yes, no) in [
            (">=24 <27", "26.14.0", "27.0.0"),
            (">= 24, < 27", "24.0.0", "23.11.0"),
            (">22 <=24", "24.12.1", "22.1.0"),
            (">24.2 <=24.3", "24.3.9", "24.2.9"),
            (">24.2.1", "24.2.2", "24.2.1"),
            ("24", "24.12.1", "25.0.0"),
            ("24.1", "24.1.3", "24.2.0"),
            ("24.1.3", "24.1.3", "24.1.4"),
            ("=24.1.3", "24.1.3", "24.1.4"),
            ("^24.1.3", "24.2.0", "25.0.0"),
            ("~24.1", "24.1.1", "24.2.0"),
            (">=24", "24.1.0", "26.0.0-rc.1"),
        ] {
            let runtime = spec(node);
            runtime.validate().unwrap();
            assert!(
                runtime.matches(&Version::parse(yes).unwrap()),
                "{node} rejected {yes}"
            );
            assert!(
                !runtime.matches(&Version::parse(no).unwrap()),
                "{node} accepted {no}"
            );
        }
    }

    #[test]
    fn invalid_ranges_never_fall_back_to_a_default() {
        for node in [
            "",
            " ",
            ",",
            "*",
            ">=24,",
            "24,,26",
            "^",
            "24 || 26",
            ">=24\n<27",
            ">=２４",
            ">=24 <24",
            ">=25 <=24",
            "24 25",
            ">=24 >=24",
            ">24.1 <24.2",
            ">24.2.1 <24.2.2",
            ">=24.02",
            "v24",
            "24.1.1-rc",
            "24.1.2+dev",
            "node --eval",
            "/bin/node",
            "https://example.invalid",
            "$(node)",
            &"2".repeat(97),
        ] {
            let runtime = spec(node);
            assert!(runtime.validate().is_err(), "{node:?}");
            assert!(!runtime.matches(&Version::new(26, 14, 0)));
            assert!(serde_json::from_value::<NodeRuntime>(json!({"node":node})).is_err());
        }
    }

    #[test]
    fn worker_requires_an_explicit_valid_runtime_or_none_at_all() {
        let mut input = json!({
            "manifestVersion":1, "id":"test.worker", "name":"Worker",
            "version":"1.0.0", "api":"^1.3", "execution":"worker", "main":"main.mjs"
        });
        let legacy: WorkerManifest = serde_json::from_value(input.clone()).unwrap();
        assert!(legacy.runtime.is_none());
        assert!(
            serde_json::to_value(legacy)
                .unwrap()
                .get("runtime")
                .is_none()
        );
        input["runtime"] = json!({"node":">=24 <27"});
        let worker: WorkerManifest = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(worker.runtime, Some(spec(">=24 <27")));
        for invalid in [
            json!(null),
            json!(["24"]),
            json!({}),
            json!({"node":null}),
            json!({"node":"<"}),
            json!({"node":"24","path":"other"}),
        ] {
            input["runtime"] = invalid;
            assert!(serde_json::from_value::<WorkerManifest>(input.clone()).is_err());
        }
        assert!(serde_json::from_str::<NodeRuntime>(r#"{"node":"24","node":"26"}"#).is_err());
    }

    #[test]
    fn worker_and_stdio_manifests_share_the_runtime_schema() {
        let public: Value = serde_json::from_str(include_str!(
            "../../../docs/schemas/peregrine-plugin-v1.json"
        ))
        .unwrap();
        assert_eq!(public["properties"]["runtime"], schema());
    }
}
