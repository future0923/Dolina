//! Native extension points for @ suggestions and explicit pre-send context.
//! Syntax descriptions are always registered, even while their plugin is off:
//! a stale reference must not silently become an ordinary prompt.

use std::path::Path;

use crate::extensions::{Base, Overrides, Result, knowledge::Hit};

type Mentions = fn(&Path, &Path, &str, &Overrides) -> Vec<Base>;
type Resolve = fn(&Path, &Path, &str, &Overrides) -> Result<Vec<Hit>>;

pub(crate) struct Provider {
    pub plugin: &'static str,
    pub name: &'static str,
    pub recognizes: fn(&str) -> bool,
    pub mentions: Mentions,
    pub resolve: Resolve,
}

impl Provider {
    pub(crate) fn available(&self, root: &Path) -> bool {
        super::is_active(root, self.plugin)
    }

    pub(crate) fn lookup(&self, root: &Path, project: &Path, text: &str, overrides: &Overrides) -> Result<Vec<Hit>> {
        if !self.available(root) {
            return Err(format!("{}插件已关闭，草稿已保留", self.name));
        }
        (self.resolve)(root, project, text, overrides)
    }
}

pub(crate) fn mentions(root: &Path, project: &Path, query: &str, overrides: &Overrides) -> Vec<Base> {
    crate::builtin::INPUT_CONTEXTS.iter().filter(|provider| provider.available(root))
        .flat_map(|provider| (provider.mentions)(root, project, query, overrides)).collect()
}

pub(crate) fn for_text(text: &str) -> Option<&'static Provider> {
    crate::builtin::INPUT_CONTEXTS.iter().find(|provider| (provider.recognizes)(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{Library, Scope, knowledge};

    #[test]
    fn disabling_knowledge_hides_mentions_and_revokes_existing_reference() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let docs = tempfile::tempdir().unwrap();
        std::fs::write(docs.path().join("checklist.md"), "# Checklist\nverify rollback plan").unwrap();
        let base = Base {
            id: "release".into(), name: "Release".into(), dir: docs.path().into(),
            scope: Scope::All, on: true, owner: None,
        };
        Library::update(root.path(), |state| {
            state.knowledge.push(base.clone());
            Ok(())
        }).unwrap();
        knowledge::index(root.path(), &base, false).unwrap();
        let overrides = Overrides::default();
        let text = "@kb:release rollback";
        let provider = for_text(text).unwrap();
        assert!(for_text("@ordinary-file rollback").is_none());
        assert_eq!(mentions(root.path(), project.path(), "release", &overrides).len(), 1);
        assert_eq!(provider.lookup(root.path(), project.path(), text, &overrides).unwrap().len(), 1);
        super::super::set_enabled(root.path(), provider.plugin, false).unwrap();
        assert!(mentions(root.path(), project.path(), "release", &overrides).is_empty());
        assert!(for_text(text).is_some());
        assert!(provider.lookup(root.path(), project.path(), text, &overrides).unwrap_err().contains("草稿已保留"));
        super::super::set_enabled(root.path(), provider.plugin, true).unwrap();
        assert_eq!(provider.lookup(root.path(), project.path(), text, &overrides).unwrap().len(), 1);
    }
}
