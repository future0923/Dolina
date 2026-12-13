//! Headless source SDK. No GPUI, process runtime or application dependency.
pub mod commands;
pub mod project;
pub mod references;
pub mod storage;
pub mod tasks;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Static metadata only. Registration never runs plugin code.
#[derive(Clone, Copy, Debug)]
pub struct CoreRegistration {
    pub id: &'static str,
    pub version: &'static str,
    pub sdk: &'static str,
    pub requires: &'static [&'static str],
    pub provides: &'static [&'static str],
}

impl CoreRegistration {
    pub const fn pages(id: &'static str) -> Self {
        Self {
            id,
            version: "0.0.0",
            sdk: "^0.1",
            requires: &[],
            provides: &[],
        }
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
}

/// One verdict per input, in declaration order. Local errors (e.g. page collisions)
/// participate in dependency checks before publishing anything.
pub fn validate(
    entries: &[(CoreRegistration, Result<(), String>)],
    reserved: &[&str],
    services: &[&str],
) -> Vec<Result<(), String>> {
    let sdk = semver::Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
    let mut ids = BTreeMap::new();
    let mut providers = BTreeMap::new();
    for (entry, _) in entries {
        *ids.entry(entry.id).or_insert(0) += 1;
        for &key in entry.provides {
            *providers.entry(key).or_insert(0) += 1;
        }
    }
    let mut results: Vec<_> = entries
        .iter()
        .map(|(entry, local)| {
            local.clone()?;
            if !valid_id(entry.id) || ids[entry.id] != 1 || reserved.contains(&entry.id) {
                return Err(format!("插件标识无效或重复 {}", entry.id));
            }
            if semver::Version::parse(entry.version).is_err()
                || !semver::VersionReq::parse(entry.sdk).is_ok_and(|req| req.matches(&sdk))
            {
                return Err(format!(
                    "插件版本 {} 或 SDK 要求 {} 无效，当前 SDK {sdk}",
                    entry.version, entry.sdk
                ));
            }
            for key in entry.provides {
                if !valid_id(key) || providers[key] > 1 || services.contains(key) {
                    return Err(format!("服务标识无效或重复 {key}"));
                }
            }
            for key in entry.requires {
                if !valid_id(key) || (!services.contains(key) && !providers.contains_key(key)) {
                    return Err(format!("缺少服务 {key}"));
                }
            }
            Ok(())
        })
        .collect();
    let mut ready: BTreeSet<_> = services.iter().copied().collect();
    loop {
        let before = ready.len();
        for ((entry, _), result) in entries.iter().zip(&results) {
            if result.is_ok() && entry.requires.iter().all(|k| ready.contains(k)) {
                ready.extend(entry.provides);
            }
        }
        if before == ready.len() {
            break;
        }
    }
    for ((entry, _), result) in entries.iter().zip(&mut results) {
        if result.is_ok()
            && let Some(key) = entry.requires.iter().find(|k| !ready.contains(**k))
        {
            *result = Err(format!("服务依赖有环或提供方不可用 {} → {key}", entry.id));
        }
    }
    results
}

/// Only the host owns a scope. Dropping it invalidates all issued handles, including
/// those in descendant scopes, without calling back into plugin code.
#[derive(Debug)]
pub struct Scope(Lifetime);

#[derive(Clone, Debug)]
pub struct Lifetime(Arc<Token>);

#[derive(Default, Debug)]
struct Token {
    cancelled: AtomicBool,
    parent: Option<Lifetime>,
}

impl Default for Scope {
    fn default() -> Self {
        Self(Lifetime(Arc::default()))
    }
}

impl PartialEq for Lifetime {
    fn eq(&self, rhs: &Self) -> bool {
        Arc::ptr_eq(&self.0, &rhs.0)
    }
}
impl Eq for Lifetime {}

impl Scope {
    pub fn lifetime(&self) -> Lifetime {
        self.0.clone()
    }

    pub fn is_current(&self) -> bool {
        self.0.is_current()
    }

    pub fn child(parent: &Lifetime) -> Self {
        Self(Lifetime(Arc::new(Token {
            parent: Some(parent.clone()),
            ..Default::default()
        })))
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        self.0.0.cancelled.store(true, Ordering::Release);
    }
}

impl Lifetime {
    /// Check again on the UI thread before applying an asynchronous result.
    pub fn is_current(&self) -> bool {
        !self.0.cancelled.load(Ordering::Acquire)
            && self.0.parent.as_ref().is_none_or(Self::is_current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_is_atomic_and_order_independent() {
        let page = CoreRegistration::pages;
        let declarations = [
            CoreRegistration {
                requires: &["data"],
                ..page("consumer")
            },
            CoreRegistration {
                provides: &["data"],
                requires: &["settings"],
                ..page("source")
            },
            page("duplicate"),
            page("duplicate"),
            page("reserved"),
            CoreRegistration {
                sdk: "^9",
                ..page("future")
            },
            CoreRegistration {
                requires: &["absent"],
                ..page("missing")
            },
            CoreRegistration {
                requires: &["b"],
                provides: &["a"],
                ..page("first")
            },
            CoreRegistration {
                requires: &["a"],
                provides: &["b"],
                ..page("second")
            },
            CoreRegistration {
                provides: &["settings"],
                ..page("shadow")
            },
            CoreRegistration {
                provides: &["shared"],
                ..page("one")
            },
            CoreRegistration {
                provides: &["shared"],
                ..page("two")
            },
            CoreRegistration {
                requires: &["shared"],
                ..page("dependent")
            },
        ];
        let mut entries = declarations.map(|d| (d, Ok(())));
        let results = validate(&entries, &["reserved"], &["settings"]);
        assert!(results[..2].iter().all(Result::is_ok));
        assert!(results[2..].iter().all(Result::is_err));
        entries[1].1 = Err("bad page".into());
        assert!(validate(&entries, &[], &["settings"])[0].is_err());
        assert!(validate(&[], &[], &[]).is_empty());
    }

    #[test]
    fn old_callbacks_do_not_revive_or_cancel_siblings() {
        let owner = Scope::default();
        let first = Scope::child(&owner.lifetime());
        let second = Scope::child(&owner.lifetime());
        let stale = first.lifetime();
        drop(first);
        assert!(!stale.is_current());
        assert!(second.lifetime().is_current());
        drop(owner);
        let replacement = Scope::default();
        assert!(replacement.lifetime().is_current());
        assert!(!second.lifetime().is_current());
        assert_ne!(stale, replacement.lifetime());
    }
}
