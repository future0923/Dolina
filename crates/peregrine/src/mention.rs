//! Project file references: index names, never read file contents.

use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui_kit::component::input::{InlineToken, InputContent};

use crate::store::project_name;

const MAX_FILES_PER_ROOT: usize = 16_000;
const MAX_WALK_ENTRIES: usize = 80_000;
pub const MAX_RESULTS: usize = 8;

#[derive(Clone)]
pub struct File {
    pub root: PathBuf,
    pub relative: PathBuf,
    lookup: String,
}

impl File {
    pub fn name(&self) -> String {
        project_name(&self.relative)
    }

    pub fn reference(&self, cwd: &Path, primary: Option<&Path>) -> String {
        let path = if primary == Some(self.root.as_path()) && self.root == cwd {
            self.relative.clone()
        } else {
            self.root.join(&self.relative)
        };
        let path = path.to_string_lossy();
        if path
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | '@'))
        {
            format!(
                "@{} ",
                serde_json::to_string(path.as_ref()).expect("string serialization")
            )
        } else {
            format!("@{path} ")
        }
    }

    /// The editor stores the actual reference as the token's source text.
    /// Its trailing separator belongs to the same undo/delete unit.
    pub fn token(&self, cwd: &Path, primary: Option<&Path>, indexed: &[File]) -> InlineToken {
        InlineToken::new(
            self.root
                .join(&self.relative)
                .to_string_lossy()
                .into_owned(),
            self.reference(cwd, primary),
        )
        .with_label(self.label(indexed))
    }

    fn label(&self, indexed: &[File]) -> String {
        let name = self.name();
        let mut same_root = false;
        let mut same_folder_name = false;
        let mut duplicate = false;
        for other in indexed
            .iter()
            .filter(|other| other.relative.file_name() == self.relative.file_name())
        {
            if other.root == self.root && other.relative == self.relative {
                continue;
            }
            duplicate = true;
            same_root |= other.root == self.root;
            same_folder_name |=
                other.root != self.root && other.root.file_name() == self.root.file_name();
        }
        if !duplicate {
            return name;
        }
        let root = if same_folder_name {
            crate::project::display_path(&self.root)
        } else {
            project_name(&self.root)
        };
        match self
            .relative
            .parent()
            .filter(|parent| same_root && !parent.as_os_str().is_empty())
        {
            Some(parent) => format!("{name} · {root}/{}", parent.display()),
            None => format!("{name} · {root}"),
        }
    }
}

/// Restoring a queued message must not flatten the references already in a draft.
pub fn prepend_to_draft(prefix: &str, draft: InputContent) -> InputContent {
    if prefix.is_empty() {
        return draft;
    }
    if draft.text().trim().is_empty() {
        return prefix.into();
    }
    let text = format!("{prefix}\n\n{}", draft.text());
    let offset = prefix.len() + 2;
    let mut content = InputContent::new(text.clone());
    for span in draft.tokens() {
        let range = span.range();
        let Ok(next) = content.with_token(
            range.start + offset..range.end + offset,
            span.token().clone(),
        ) else {
            // A malformed annotation must never discard the plain draft or its paths.
            return InputContent::new(text);
        };
        content = next;
    }
    content
}

pub fn range(text: &str, cursor: usize) -> Option<Range<usize>> {
    let before = text.get(..cursor)?;
    let start = before.rfind(char::is_whitespace).map_or(0, |pos| {
        pos + before[pos..].chars().next().unwrap().len_utf8()
    });
    let query = before[start..].strip_prefix('@')?;
    (!query.contains(['@', '"'])).then_some(start..cursor)
}

pub fn index(roots: &[PathBuf]) -> Vec<File> {
    let mut files = Vec::new();
    for root in roots.iter().filter(|root| root.is_dir()) {
        let mut walker = ignore::WalkBuilder::new(root);
        walker
            .follow_links(false)
            .require_git(false)
            .max_depth(Some(32))
            .sort_by_file_path(|a, b| a.cmp(b));
        walker.filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_some_and(|t| t.is_dir())
                || !matches!(
                    entry.file_name().to_str(),
                    Some("node_modules" | "target" | "vendor" | "__pycache__" | ".git")
                )
        });
        files.extend(
            walker
                .build()
                .take(MAX_WALK_ENTRIES)
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_some_and(|t| t.is_file()))
                .filter_map(|entry| {
                    let relative = entry.path().strip_prefix(root).ok()?.to_path_buf();
                    let readable = relative.to_str()?;
                    if readable.chars().any(char::is_control) {
                        return None;
                    }
                    let lookup = format!("{}\n{readable}", project_name(root)).to_lowercase();
                    Some(File {
                        root: root.clone(),
                        relative,
                        lookup,
                    })
                })
                .take(MAX_FILES_PER_ROOT),
        );
    }
    files
}

pub fn find(files: &[File], query: &str) -> Vec<File> {
    let query = query.to_lowercase();
    let mut hits = Vec::new();
    // Reserve the first pass for one hit per root, so a large root doesn't
    // hide matching files in the other directories.
    let mut seen = std::collections::HashSet::new();
    for file in files.iter().filter(|file| file.lookup.contains(&query)) {
        if seen.insert(&file.root) {
            hits.push(file.clone());
            if hits.len() >= MAX_RESULTS {
                return hits;
            }
        }
    }
    for file in files.iter().filter(|file| file.lookup.contains(&query)) {
        if !hits
            .iter()
            .any(|hit| hit.root == file.root && hit.relative == file.relative)
        {
            hits.push(file.clone());
            if hits.len() >= MAX_RESULTS {
                break;
            }
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_match_before_cursor_preserves_surrounding_unicode() {
        let text = "请看　@文件 后面的字";
        let cursor = "请看　@文件".len();
        assert_eq!(&text[range(text, cursor).unwrap()], "@文件");
        assert!(range("foo@bar", 7).is_none());
        assert!(range("已选 @\"some", "已选 @\"some".len()).is_none());
    }

    #[test]
    fn finds_same_name_in_two_roots_and_formats_reference() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        let extra = tmp.path().join("extra");
        for root in [&main, &extra] {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.join("README.md"), "file").unwrap();
        }
        std::fs::write(main.join(".env"), "not indexed").unwrap();
        let files = index(&[main.clone(), extra.clone()]);
        assert_eq!(files.len(), 2);
        let hits = find(&files, "readme");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].reference(&main, Some(&main)), "@README.md ");
        assert_eq!(
            hits[1].reference(&main, Some(&main)),
            format!("@{}/README.md ", extra.display())
        );
        let main_token = hits[0].token(&main, Some(&main), &files);
        let extra_token = hits[1].token(&main, Some(&main), &files);
        assert_eq!(main_token.label().as_ref(), "README.md · main");
        assert_eq!(extra_token.label().as_ref(), "README.md · extra");
        assert_eq!(main_token.text().as_ref(), "@README.md ");
        assert_eq!(
            extra_token.text().as_ref(),
            hits[1].reference(&main, Some(&main))
        );
    }

    #[test]
    fn unique_file_token_hides_path_and_leaves_quoted_source_for_pi() {
        let root = PathBuf::from("/project");
        let file = File {
            root: root.clone(),
            relative: "src/验 收.txt".into(),
            lookup: String::new(),
        };
        let token = file.token(&root, Some(&root), std::slice::from_ref(&file));
        assert_eq!(token.label().as_ref(), "验 收.txt");
        assert_eq!(token.text().as_ref(), "@\"src/验 收.txt\" ");
        assert_eq!(token.id().as_ref(), "/project/src/验 收.txt");
    }

    #[test]
    fn same_name_inside_one_root_uses_the_parent_folder() {
        let root = PathBuf::from("/project");
        let files = [
            File {
                root: root.clone(),
                relative: "api/index.ts".into(),
                lookup: String::new(),
            },
            File {
                root,
                relative: "ui/index.ts".into(),
                lookup: String::new(),
            },
        ];
        assert_eq!(files[0].label(&files), "index.ts · project/api");
        assert_eq!(files[1].label(&files), "index.ts · project/ui");
    }

    #[test]
    fn restoring_a_queued_message_rebases_tokens_by_byte_offset() {
        let token = InlineToken::new("/project/README.md", "@README.md ").with_label("README.md");
        let range = 0..token.text().len();
        let draft = InputContent::new(token.text().clone())
            .with_token(range.clone(), token.clone())
            .unwrap();
        let restored = prepend_to_draft("先看看", draft);
        let shifted = "先看看\n\n".len();
        assert_eq!(restored.text().as_ref(), "先看看\n\n@README.md ");
        assert_eq!(restored.tokens()[0].range(), shifted..shifted + range.len());
        assert_eq!(restored.tokens()[0].token(), &token);
    }
}
