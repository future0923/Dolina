use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use agent_core::{ConversationId, ItemKind, PermissionMode};
use gpui_kit::{Context, SharedString};
use serde::{Deserialize, Serialize};

use super::{Session, SessionEvent};
use crate::git::{
    Changes, FileDiff,
    snapshots::{Entry, Snapshots},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) enum ChangeScope {
    Session,
    Turn(u64),
    Main,
    #[cfg(target_os = "macos")]
    Isolated,
}

impl ChangeScope {
    pub(crate) fn is_isolated(self) -> bool {
        match self {
            #[cfg(target_os = "macos")]
            Self::Isolated => true,
            _ => false,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct History {
    head: Option<String>,
    turns: Vec<TurnChange>,
    net: Changes,
    undo: Option<(ChangeScope, Vec<FileDiff>)>,
    paths: BTreeMap<String, PathHistory>,
}

#[derive(Clone, Serialize, Deserialize)]
struct PathHistory {
    first: Entry,
    last: Entry,
    mixed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct TurnChange {
    sent_at: u64,
    prompt: String,
    changes: Changes,
    reverted: HashSet<String>,
    #[serde(default)]
    head: Option<String>,
}

pub(super) struct Start {
    git: Snapshots,
    before: String,
    head: Option<String>,
    users: usize,
}

#[derive(Default)]
pub(crate) struct SessionChanges {
    pub(super) start: Option<Start>,
    history: Arc<History>,
    pub(crate) more: HashSet<u64>,
    pub(crate) inline: HashMap<(u64, String), (bool, Instant)>,
}

fn directory(id: ConversationId) -> PathBuf {
    crate::store::conversation_store()
        .root()
        .join(id.to_string())
        .join("review")
}

fn legacy_note_location(line: &str) -> bool {
    let Some((source_and_path, location)) = line.rsplit_once(" · ") else {
        return false;
    };
    let Some((_, path)) = source_and_path.rsplit_once(" · ") else {
        return false;
    };
    let Some((side, number)) = location.split_once(':') else {
        return false;
    };
    !path.trim().is_empty() && matches!(side, "新" | "旧") && number.parse::<u32>().is_ok()
}

fn review_prompt_title(text: &str) -> String {
    let (text, _) = crate::extensions::knowledge::split_context(text);
    let text = crate::group::display_text(text);
    let (text, _) = crate::attachments::split(text);
    let mut lines = text.trim().splitn(3, '\n');
    if lines.next().is_some_and(legacy_note_location) {
        lines.next();
        if let Some(note) = lines.next().filter(|note| !note.trim().is_empty()) {
            return crate::store::first_line(note);
        }
    }
    crate::store::first_line(text.as_ref())
}

#[cfg(test)]
#[test]
fn review_titles_use_note_body_in_both_prompt_formats() {
    let note = "请修正负数 offset";
    let location = "本次会话 · pagination.py · 新:1";
    let source = "def page(items, offset, size):";
    assert_eq!(review_prompt_title(&format!("{note}\n{location}\n{source}")), note);
    assert_eq!(review_prompt_title(&format!("{location}\n{source}\n{note}")), note);
    assert_eq!(review_prompt_title("请修正分页\n更多细节"), "请修正分页");
}

impl History {
    fn save(&self, id: ConversationId) -> Result<(), String> {
        let directory = directory(id);
        let save = || -> io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(&directory)?;
            serde_json::to_writer(file.as_file_mut(), self)?;
            file.flush()?;
            file.persist(directory.join("history.json"))?;
            Ok(())
        };
        save().map_err(|error| error.to_string())
    }

    fn update_net(&mut self, git: &Snapshots) -> Result<(), String> {
        let paths = || self.paths.iter().filter(|(_, history)| !history.mixed);
        let before = git.tree(paths().map(|(path, history)| (path.as_str(), &history.first)))?;
        let after = git.tree(paths().map(|(path, history)| (path.as_str(), &history.last)))?;
        self.net = git.diff(&before, &after)?;
        Ok(())
    }

    fn observe(&mut self, path: String, before: Entry, after: Entry) {
        if let Some(history) = self.paths.get_mut(&path) {
            history.mixed |= history.last != before;
            history.last = after;
        } else {
            self.paths.insert(
                path,
                PathHistory {
                    first: before,
                    last: after,
                    mixed: false,
                },
            );
        }
    }
}

impl SessionChanges {
    pub(super) fn load(id: ConversationId) -> Self {
        let history = fs::File::open(directory(id).join("history.json"))
            .ok()
            .and_then(|file| serde_json::from_reader(io::BufReader::new(file)).ok())
            .unwrap_or_default();
        Self {
            history: Arc::new(history),
            ..Self::default()
        }
    }
}

impl Session {
    pub(super) fn start_changes(&self, id: ConversationId) -> Option<Start> {
        if self.group.is_some()
            || self.link.is_some()
            || self.automation_id().is_some()
            || crate::store::is_chat_dir(&self.cwd)
            || matches!(
                self.state().mode,
                PermissionMode::ReadOnly | PermissionMode::Plan
            )
            || !crate::workspace::changes_on()
        {
            return None;
        }
        let git = Snapshots::open(&self.cwd, &directory(id)).ok()?;
        let head = git.head();
        let before = git
            .capture()
            .map_err(|error| log::warn!("cannot capture review baseline: {error}"))
            .ok()?;
        let users = self
            .runner
            .driver()
            .items()
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::User { .. }))
            .count();
        Some(Start {
            git,
            before,
            head,
            users,
        })
    }

    pub(super) fn finish_changes(&mut self, cx: &mut Context<Self>) {
        let Some(start) = self.review_changes.start.take() else {
            return;
        };
        let Some(id) = self.conversation_id() else {
            return;
        };
        let Some(item) = self
            .runner
            .driver()
            .items()
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::User { .. }))
            .nth(start.users)
        else {
            return;
        };
        let (Some(sent_at), ItemKind::User { text, .. }) = (item.sent_at, &item.kind) else {
            return;
        };
        let result = (|| {
            let end = start.git.capture()?;
            let changes = start.git.diff(&start.before, &end)?;
            if changes.files.is_empty() {
                return Ok::<_, String>(());
            }
            let mut history = (*self.review_changes.history).clone();
            if history.turns.is_empty() {
                history.head = start.head.clone();
            }
            for (path, before, after) in start.git.path_changes(&start.before, &end)? {
                history.observe(path, before, after);
            }
            history.turns.retain(|turn| turn.sent_at != sent_at);
            history.turns.push(TurnChange {
                sent_at,
                prompt: review_prompt_title(text),
                changes,
                reverted: HashSet::new(),
                head: start.head,
            });
            history.update_net(&start.git)?;
            history.save(id)?;
            self.review_changes.history = Arc::new(history);
            Ok(())
        })();
        if let Err(error) = result {
            log::warn!("cannot finish review snapshot: {error}");
        }
        self.mark_change_row(sent_at, cx);
    }

    fn mark_change_row(&mut self, sent_at: u64, cx: &mut Context<Self>) {
        for row in 0..self.items.len() {
            if self.change_turn_at(row) == Some(sent_at) {
                self.changed_rows.insert(row);
            }
        }
        self.finish_frame(cx);
        cx.notify();
    }

    pub(crate) fn change_turn_at(&self, row: usize) -> Option<u64> {
        let item = self.items.get(row)?;
        if !matches!(item.kind, ItemKind::Assistant { .. }) {
            return None;
        }
        if self.items[row + 1..]
            .iter()
            .take_while(|item| !matches!(item.kind, ItemKind::User { .. }))
            .any(|item| matches!(item.kind, ItemKind::Assistant { .. }))
        {
            return None;
        }
        self.items[..row]
            .iter()
            .rev()
            .find(|item| matches!(item.kind, ItemKind::User { .. }))?
            .sent_at
    }

    pub(crate) fn review_sources(&self) -> Vec<(ChangeScope, SharedString)> {
        self.review_changes
            .history
            .turns
            .iter()
            .rev()
            .map(|turn| {
                let title = if legacy_note_location(&turn.prompt) {
                    self.items.iter().find_map(|item| {
                        if item.sent_at == Some(turn.sent_at)
                            && let ItemKind::User { text } = &item.kind
                        {
                            return Some(review_prompt_title(text));
                        }
                        None
                    }).unwrap_or_else(|| turn.prompt.clone())
                } else {
                    turn.prompt.clone()
                };
                (ChangeScope::Turn(turn.sent_at), title.into())
            })
            .collect()
    }

    pub(crate) fn review_source(&self, scope: ChangeScope) -> (&[FileDiff], usize) {
        let history = &self.review_changes.history;
        match scope {
            ChangeScope::Session => (&history.net.files, 0),
            ChangeScope::Main => (&[], 0),
            #[cfg(target_os = "macos")]
            ChangeScope::Isolated => (self.isolated.as_ref().map_or(&[], |run| run.files()), 0),
            ChangeScope::Turn(sent_at) => history
                .turns
                .iter()
                .find(|turn| turn.sent_at == sent_at)
                .map_or((&[], 0), |turn| {
                    (turn.changes.files.as_slice(), turn.reverted.len())
                }),
        }
    }

    pub(crate) fn mixed_review_paths(&self) -> usize {
        self.review_changes
            .history
            .paths
            .values()
            .filter(|history| history.mixed)
            .count()
    }

    pub(crate) fn review_file_reverted(&self, scope: ChangeScope, path: &str) -> bool {
        let ChangeScope::Turn(sent_at) = scope else {
            return false;
        };
        self.review_changes
            .history
            .turns
            .iter()
            .any(|turn| turn.sent_at == sent_at && turn.reverted.contains(path))
    }

    pub(crate) fn toggle_inline_review(
        &mut self,
        sent_at: u64,
        path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = path {
            let value = self
                .review_changes
                .inline
                .entry((sent_at, path))
                .or_insert((false, Instant::now()));
            *value = (!value.0, Instant::now());
        } else if !self.review_changes.more.remove(&sent_at) {
            self.review_changes.more.insert(sent_at);
        }
        self.mark_change_row(sent_at, cx);
    }

    pub(crate) fn can_restore_review(&self, scope: ChangeScope) -> bool {
        self.review_changes
            .history
            .undo
            .as_ref()
            .is_some_and(|(source, _)| *source == scope)
    }

    pub(crate) fn change_snapshots(&self) -> Option<(PathBuf, PathBuf)> {
        Some((self.cwd.clone(), directory(self.conversation_id()?)))
    }

    pub(crate) fn apply_review(
        &mut self,
        scope: ChangeScope,
        path: Option<&str>,
        restore: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_running() || scope == ChangeScope::Main || scope.is_isolated() {
            return;
        }
        let Some(id) = self.conversation_id() else {
            return;
        };
        let result: Result<_, String> = (|| {
            let files = if restore {
                self.review_changes
                    .history
                    .undo
                    .as_ref()
                    .filter(|(source, _)| *source == scope)
                    .map(|(_, files)| files.clone())
                    .unwrap_or_default()
            } else {
                self.review_source(scope)
                    .0
                    .iter()
                    .filter(|file| {
                        path.is_none_or(|path| file.path == path)
                            && !self.review_file_reverted(scope, &file.path)
                    })
                    .cloned()
                    .collect()
            };
            if files.is_empty() {
                return Ok(None);
            }
            let git = Snapshots::open(&self.cwd, &directory(id))?;
            let history = &self.review_changes.history;
            let head = match scope {
                ChangeScope::Session => history.head.as_deref(),
                ChangeScope::Turn(sent_at) => history
                    .turns
                    .iter()
                    .find(|turn| turn.sent_at == sent_at)
                    .and_then(|turn| turn.head.as_deref()),
                ChangeScope::Main => return Ok(None),
                #[cfg(target_os = "macos")]
                ChangeScope::Isolated => return Ok(None),
            };
            let before = git.capture()?;
            let crate::git::snapshots::RevertResult { applied, skipped } =
                git.revert(&files, !restore, head)?;
            let history = Arc::make_mut(&mut self.review_changes.history);
            for turn in &mut history.turns {
                if scope == ChangeScope::Session || scope == ChangeScope::Turn(turn.sent_at) {
                    for file in &applied {
                        if restore {
                            turn.reverted.remove(&file.path);
                        } else if turn
                            .changes
                            .files
                            .iter()
                            .any(|original| original.path == file.path)
                        {
                            turn.reverted.insert(file.path.clone());
                        }
                    }
                }
            }
            for (path, before, after) in git.path_changes(&before, &git.capture()?)? {
                if applied.iter().any(|file| file.path == path) {
                    history.observe(path, before, after);
                }
            }
            let count = applied.len();
            let undo = if restore {
                files
                    .into_iter()
                    .filter(|file| !applied.iter().any(|done| done.path == file.path))
                    .collect()
            } else {
                applied
            };
            history.undo = (!undo.is_empty()).then_some((scope, undo));
            history.update_net(&git)?;
            history.save(id)?;
            Ok(Some((count, skipped)))
        })();
        match result {
            Ok(Some((count, skipped))) => {
                let action = if restore { "恢复" } else { "撤回" };
                let suffix = if skipped.is_empty() {
                    String::new()
                } else {
                    format!("，保留 {} 个文件：{}", skipped.len(), skipped.join("、"))
                };
                cx.emit(SessionEvent::Notify(
                    format!("已{action} {count} 个文件{suffix}").into(),
                ));
            }
            Ok(None) => {}
            Err(error) => cx.emit(SessionEvent::Notify(
                format!("无法安全{}：{error}", if restore { "恢复" } else { "撤回" }).into(),
            )),
        }
        for row in 0..self.items.len() {
            if self.change_turn_at(row).is_some() {
                self.changed_rows.insert(row);
            }
        }
        self.finish_frame(cx);
        cx.emit(SessionEvent::FilesMayHaveChanged);
        cx.notify();
    }
}
