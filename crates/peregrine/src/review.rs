//! The "改动" panel: unstaged changes of the active session's project, with
//! hunk-level stage and revert, and commit.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, EventEmitter, HighlightStyle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, Task, Window,
    TestSupportExt as _, WeakEntity, div, point, px, relative,
};

use crate::git::{self, Changes, FileDiff, FileStatus, LineKind};
use crate::plugins::worker::points::{self, Offer};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use peregrine_plugin_api::points::{Comment, Severity};
use crate::session::Session;
use crate::theme::{self, color};
use crate::widgets::entrance;

mod history;
pub(crate) use history::render_turn_changes;

/// Files with more changed lines start collapsed.
const AUTO_EXPAND_LINES: usize = 400;
/// Upper bound on diff lines drawn per file.
const MAX_FILE_LINES: usize = 2000;
/// A jump waits for the panel to finish sliding in before it scrolls.
const JUMP_DELAY: Duration = Duration::from_millis(320);
const JUMP_SCROLL: Duration = Duration::from_millis(420);
/// The header of the file jumped to glows in the accent color, then fades.
const FLASH: Duration = Duration::from_millis(1400);
const FILE_HEADER_HEIGHT: f32 = 38.;

pub enum ReviewEvent {
    Message(SharedString),
    Close,
    Wide,
    Notes(SharedString),
}

/// What a `reviewProviders` plugin said about the changes about to be committed.
struct Notes {
    plugin: String,
    comments: Option<Vec<Comment>>,
    open: bool,
    toggled: Option<Instant>,
    run: u64,
}

/// A requested scroll to one file's diff.
struct Jump {
    path: String,
    requested: Instant,
    /// Set once the target is measured: the start and end offsets and when the scroll began.
    scroll: Option<(f32, f32, Instant)>,
}

pub struct ReviewPanel {
    cwd: Option<PathBuf>,
    session: Option<WeakEntity<Session>>,
    is_repository: bool,
    changes: Changes,
    loading: bool,
    error: Option<String>,
    expanded: HashMap<String, bool>,
    scroll_handle: ScrollHandle,
    jump: Option<Jump>,
    flash: Option<(String, Instant)>,
    _refresh: Option<Task<()>>,
    reviewers: Vec<Offer>,
    reviewer_revision: u64,
    notes: Option<Notes>,
    runs: u64,
    history: history::ReviewHistory,
    saved_history: HashMap<gpui_kit::EntityId, history::ReviewHistory>,
    focus: gpui_kit::FocusHandle,
}

impl EventEmitter<ReviewEvent> for ReviewPanel {}

impl ReviewPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        ReviewPanel {
            cwd: None,
            session: None,
            is_repository: false,
            changes: Changes::default(),
            loading: false,
            error: None,
            expanded: HashMap::new(),
            scroll_handle: ScrollHandle::new(),
            jump: None,
            flash: None,
            _refresh: None,
            reviewers: Vec::new(),
            reviewer_revision: crate::extensions::library_change(),
            notes: None,
            runs: 0,
            history: history::ReviewHistory::default(),
            saved_history: HashMap::new(),
            focus: cx.focus_handle(),
        }
    }

    pub fn file_count(&self) -> usize {
        self.changes.files.len()
    }

    pub fn changes(&self) -> &Changes {
        &self.changes
    }

    pub fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    pub fn set_session(&mut self, session: Option<WeakEntity<Session>>) {
        if self.session != session {
            let previous = std::mem::take(&mut self.history);
            if let Some(old) = self.session.as_ref().and_then(WeakEntity::upgrade) {
                self.saved_history.insert(old.entity_id(), previous);
            }
            if let Some(new) = session.as_ref().and_then(WeakEntity::upgrade)
                && let Some(history) = self.saved_history.remove(&new.entity_id())
            { self.history = history; }
        }
        self.session = session;
    }

    pub fn set_cwd(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.cwd == cwd {
            return;
        }
        self.cwd = cwd;
        self.notes = None;
        self.changes = Changes::default();
        self.expanded.clear();
        self.refresh(cx);
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.reviewer_revision = crate::extensions::library_change();
        let Some(cwd) = self.cwd.clone() else {
            return;
        };
        self.loading = true;
        cx.notify();
        self._refresh = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let is_repository = git::is_repository(&cwd);
                    let changes = if is_repository { git::changes(&cwd).map(Some) } else { Ok(None) };
                    let reviewers = points::review_providers(&crate::extensions::root(), &cwd);
                    (is_repository, changes, reviewers)
                })
                .await;
            this.update(cx, |this, cx| {
                this.loading = false;
                this.reviewers = result.2;
                this.is_repository = result.0;
                match result.1 {
                    Ok(changes) => {
                        this.changes = changes.unwrap_or_default();
                        this.error = None;
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn stage_all(&mut self, cx: &mut Context<Self>) {
        self.run(cx, |cwd| git::stage_all(cwd).map(|_| String::new()));
    }

    fn toggle_stage_all(&mut self, cx: &mut Context<Self>) {
        if self.changes.unstaged_blocks() == 0 {
            self.run(cx, |cwd| git::unstage_all(cwd).map(|_| String::new()));
        } else {
            self.stage_all(cx);
        }
    }

    /// Expand `path`, scroll its diff into view and flash its header.
    pub fn jump_to(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.session.as_ref().and_then(WeakEntity::upgrade) {
            let scope = crate::session::ChangeScope::Session;
            let found = session.read(cx).review_source(scope).0.iter().find(|file| {
                file.path == path || path.ends_with(&format!("/{}", file.path))
            }).map(|file| file.path.clone());
            if let Some(found) = found {
                self.open_history(scope, Some(found), cx);
                return;
            }
        }
        self.show_worktree(cx);
        // Tool calls may name a file by an absolute or cwd-relative path, git by a repository-relative one.
        let found = self.changes.files.iter().find(|file| {
            file.path == path || path.ends_with(&format!("/{}", file.path)) || file.path.ends_with(&format!("/{path}"))
        });
        let Some(path) = found.map(|file| file.path.clone()) else {
            cx.emit(ReviewEvent::Message("这个文件的改动已经撤销或提交".into()));
            return;
        };
        self.expanded.insert(path.clone(), true);
        self.jump = Some(Jump { path, requested: Instant::now(), scroll: None });
        cx.notify();
    }

    /// Advance a pending jump by one frame.
    fn step_jump(&mut self, window: &mut Window, cx: &gpui_kit::App) {
        let Some(jump) = self.jump.as_mut() else {
            return;
        };
        window.request_animation_frame();
        if jump.scroll.is_none() {
            if !cx.reduce_motion() && jump.requested.elapsed() < JUMP_DELAY {
                return;
            }
            let index = self.changes.files.iter().position(|file| file.path == jump.path);
            let Some(item) = index.and_then(|index| self.scroll_handle.bounds_for_item(index)) else {
                self.jump = None;
                return;
            };
            let from = f32::from(self.scroll_handle.offset().y);
            let top_in_content = f32::from(item.top() - self.scroll_handle.bounds().top());
            let to = -top_in_content.clamp(0., f32::from(self.scroll_handle.max_offset().y));
            jump.scroll = Some((from, to, Instant::now()));
            self.flash = (!cx.reduce_motion()).then(|| (jump.path.clone(), Instant::now()));
        }
        let Some((from, to, started)) = jump.scroll else {
            return;
        };
        let progress = entrance(Some(started), JUMP_SCROLL, window, cx);
        self.scroll_handle.set_offset(point(px(0.), px(from + (to - from) * progress)));
        if progress >= 1. {
            self.jump = None;
        }
    }

    /// Accent wash on a file header: full for the first 40% of the flash, then fading out.
    fn flash_alpha(&self, path: &str, window: &mut Window, cx: &gpui_kit::App) -> f32 {
        if cx.reduce_motion() { return 0.; }
        let Some((flashed, started)) = &self.flash else {
            return 0.;
        };
        let linear = started.elapsed().as_secs_f32() / FLASH.as_secs_f32();
        if flashed != path || linear >= 1. {
            return 0.;
        }
        window.request_animation_frame();
        0.18 * (1. - ((linear - 0.4) / 0.6).max(0.))
    }

    /// Hands what is about to be committed to one plugin. Only the newest run
    /// counts; 停止 drops it and the plugin's late answer is ignored.
    fn run_review(&mut self, offer: Offer, cx: &mut Context<Self>) {
        let Some(cwd) = self.cwd.clone() else { return; };
        self.runs += 1;
        let run = self.runs;
        self.notes = Some(Notes { plugin: offer.plugin_name.clone(), comments: None, open: true, toggled: None, run });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move {
                let scope = git::commit_scope(&cwd)?;
                points::review(&crate::extensions::root(), &cwd, &offer.point, points::changes(&cwd, &scope.diff))
            }).await;
            this.update(cx, |this, cx| {
                if this.notes.as_ref().is_none_or(|notes| notes.run != run) { return; }
                match result {
                    Ok(comments) => if let Some(notes) = this.notes.as_mut() { notes.comments = Some(comments); },
                    Err(error) => {
                        let plugin = this.notes.take().map(|notes| notes.plugin).unwrap_or_default();
                        cx.emit(ReviewEvent::Message(format!("「{plugin}」没有完成审查：{error}").into()));
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn render_notes(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notes = self.notes.as_ref()?;
        let shell = v_flex().id("review-notes").test_support().mx(px(14.)).mt(px(10.)).mb(px(4.)).border_1()
            .border_color(color(theme::LINE)).rounded(px(10.)).bg(color(theme::RAISED)).overflow_hidden();
        let Some(comments) = &notes.comments else {
            return Some(shell.child(h_flex().h(px(36.)).px(px(12.)).gap(px(8.)).text_size(px(12.5)).text_color(color(theme::TEXT_2))
                .child(crate::widgets::running_label("review-notes-running", format!("插件「{}」正在审查，最多等 30 秒…", notes.plugin)))
                .child(div().flex_1())
                .child(Button::new("review-notes-stop").ghost().small().label("停止").on_click(cx.listener(|this, _, _, cx| {
                    this.notes = None;
                    cx.emit(ReviewEvent::Message("已停止审查".into()));
                    cx.notify();
                })))).into_any_element());
        };
        let open = notes.open;
        let progress = entrance(notes.toggled, Duration::from_millis(200), window, cx);
        let rotation = if open { progress } else { 1. - progress };
        let header = h_flex().id("review-notes-toggle").test_support().tab_index(0).h(px(36.)).px(px(12.)).gap(px(8.))
            .role(Role::Button).aria_label(format!("「{}」的审查意见，{} 条", notes.plugin, comments.len()))
            .text_size(px(12.5)).text_color(color(theme::TEXT_2)).cursor_pointer()
            .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
            .child(Icon::new(Lucide::ChevronRight).size(px(14.)).rotate(gpui_kit::radians(rotation * std::f32::consts::FRAC_PI_2)))
            .child(format!("「{}」的审查意见", notes.plugin))
            .child(div().text_color(color(theme::FAINT)).child(comments.len().to_string()))
            .child(div().flex_1())
            .child(div().text_size(px(12.)).text_color(color(theme::FAINT)).child("只读了要提交的改动"))
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(notes) = this.notes.as_mut() {
                    notes.open = !notes.open;
                    notes.toggled = Some(Instant::now());
                }
                cx.notify();
            }));
        let rows = comments.iter().enumerate().map(|(index, comment)| {
            let (tint, background) = match comment.severity {
                Severity::Error => (color(theme::RED), theme::alpha(theme::RED, 0.1)),
                Severity::Warning => (color(theme::ACCENT_TEXT), theme::alpha(theme::ACCENT, 0.1)),
                Severity::Info => (color(theme::MUTED), color(theme::HOVER)),
            };
            let path = comment.path.clone();
            let location = match comment.line { Some(line) => format!("{}:{line}", comment.path), None => comment.path.clone() };
            h_flex().id(("review-note", index)).test_support().tab_index(0).items_start().gap(px(10.)).px(px(12.)).py(px(8.))
                .role(Role::Button).aria_label(format!("{location}，{}，{}", comment.severity.label(), comment.text))
                .text_size(px(12.5)).cursor_pointer().hover(|style| style.bg(color(theme::HOVER)))
                .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                .child(div().flex_none().px(px(6.)).py(px(1.)).rounded(px(5.)).text_size(px(11.)).text_color(tint).bg(background)
                    .child(comment.severity.label()))
                .child(v_flex().min_w_0().gap(px(2.))
                    .child(div().truncate().text_size(px(11.5)).text_color(color(theme::FAINT)).font_family(cx.theme().mono_font_family.clone()).child(location))
                    .child(div().text_color(color(theme::TEXT)).line_height(relative(1.5)).child(comment.text.clone())))
                .on_click(cx.listener(move |this, _, _, cx| this.jump_to(&path, cx)))
                .into_any_element()
        }).collect::<Vec<_>>();
        Some(shell.child(header).when(open, |shell| shell.child(v_flex().border_t_1().border_color(color(theme::LINE_SOFT)).children(rows))).into_any_element())
    }

    pub fn open_commit_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.changes.files.is_empty() && self.changes.staged_files == 0 {
            cx.emit(ReviewEvent::Message("没有可提交的改动".into()));
            return;
        }
        if let Some(cwd) = self.cwd.clone() {
            crate::commit_dialog::open(cwd, self.session.as_ref().and_then(WeakEntity::upgrade), cx.entity().downgrade(), window, cx);
        }
    }

    fn confirm_revert_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.entity();
        let count = self.changes.files.iter().filter(|file| file.has_unstaged).count();
        window.open_dialog(cx, move |dialog, _, _| {
            let panel = panel.clone();
            dialog
                .title("撤销全部改动？")
                .child(format!("{count} 个文件的未暂存改动会被丢弃，新建的未跟踪文件会被删除。"))
                .footer(
                    DialogFooter::new()
                        .child(Button::new("cancel-revert").outline().label("取消").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("confirm-revert").danger().label("撤销全部").on_click(move |_, window, cx| {
                            panel.update(cx, |panel, cx| {
                                let changes = panel.changes.clone();
                                panel.run(cx, move |cwd| git::revert_all(cwd, &changes).map(|_| String::new()));
                            });
                            window.close_dialog(cx);
                        })),
                )
        });
    }

    /// Run a git operation off the main thread, then refresh.
    fn run(&mut self, cx: &mut Context<Self>, operation: impl FnOnce(&Path) -> Result<String, String> + Send + 'static) {
        let Some(cwd) = self.cwd.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { operation(git::worktree::review_root(&cwd)?) }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(message) if !message.is_empty() => cx.emit(ReviewEvent::Message(message.into())),
                    Ok(_) => {}
                    Err(error) => cx.emit(ReviewEvent::Message(format!("git 操作失败：{error}").into())),
                }
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    fn file_operation(&mut self, file_index: usize, cx: &mut Context<Self>, operation: fn(&Path, &FileDiff) -> Result<(), String>) {
        let Some(file) = self.changes.files.get(file_index).cloned() else {
            return;
        };
        self.run(cx, move |cwd| operation(cwd, &file).map(|_| String::new()));
    }

    fn hunk_operation(
        &mut self,
        file_index: usize,
        hunk_index: usize,
        cx: &mut Context<Self>,
        operation: fn(&Path, &FileDiff, &git::Hunk) -> Result<(), String>,
    ) {
        let Some(file) = self.changes.files.get(file_index).cloned() else {
            return;
        };
        let Some(hunk) = file.hunks.get(hunk_index).cloned() else {
            return;
        };
        self.run(cx, move |cwd| operation(cwd, &file, &hunk).map(|_| String::new()));
    }

    fn is_expanded(&self, file: &FileDiff) -> bool {
        let changed = file.additions + file.deletions;
        self.expanded.get(&file.path).copied().unwrap_or(changed <= AUTO_EXPAND_LINES)
    }

    fn render_file_header(&self, file_index: usize, file: &FileDiff, flash: f32, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let muted = theme.muted_foreground;
        let expanded = self.is_expanded(file);
        let path = file.path.clone();
        let tag = match file.status {
            FileStatus::Untracked | FileStatus::Added => Some("新文件"),
            FileStatus::Deleted => Some("已删除"),
            FileStatus::Renamed => Some("已重命名"),
            FileStatus::Modified => None,
        };

        h_flex()
            .id(("file", file_index))
            .relative()
            .h(px(FILE_HEADER_HEIGHT))
            .px(px(18.))
            .gap_2()
            .bg(color(theme::REVIEW_FILE))
            .border_y_1()
            .border_color(color(theme::LINE_SOFT))
            .text_size(px(12.5))
            .text_color(color(theme::TEXT_2))
            .cursor_pointer()
            .hover(|style| style.bg(color(theme::REVIEW_FILE_HOVER)))
            .when(flash > 0., |this| this.child(div().absolute().inset_0().bg(theme::alpha(theme::ACCENT, flash))))
            .child(Icon::new(if expanded { Lucide::ChevronDown } else { Lucide::ChevronRight }).size_3p5().text_color(muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(mono.clone())
                    .child(file.path.clone()),
            )
            .when_some(tag, |this, tag| {
                this.child(
                    div()
                        .px_1p5()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(theme::alpha(theme::GREEN, 0.45))
                        .text_color(color(theme::ADDED))
                        .text_size(px(11.))
                        .child(tag),
                )
            })
            .child(line_counts(file.additions, file.deletions))
            .on_click(cx.listener(move |this, _, _, cx| {
                let current = this.changes.files.iter().find(|file| file.path == path).map(|file| this.is_expanded(file));
                this.expanded.insert(path.clone(), !current.unwrap_or(true));
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_file(&self, file_index: usize, file: &FileDiff, flash: f32, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let muted = cx.theme().muted_foreground;
        let header = self.render_file_header(file_index, file, flash, cx);
        let mut body: Vec<AnyElement> = Vec::new();
        if self.is_expanded(file) {
            if file.binary {
                body.push(div().px_3().py_2().text_size(px(12.)).text_color(muted).child("二进制文件").into_any_element());
            }
            let mut drawn = 0;
            for (hunk_index, hunk) in file.hunks.iter().enumerate() {
                if drawn >= MAX_FILE_LINES {
                    body.push(div().id(("review-more-files", file_index)).test_support().px_3().py_2().text_size(px(12.)).text_color(muted)
                        .child("改动过多，剩余部分未显示").into_any_element());
                    break;
                }
                body.push(
                    h_flex()
                        .pl(px(98.))
                        .pr(px(16.))
                        .h(px(23.))
                        .flex()
                        .items_center()
                        .bg(theme::alpha(theme::SLATE, 0.06))
                        .font_family(mono.clone())
                        .text_size(px(12.5))
                        .text_color(color(theme::SLATE))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().child(hunk.header.clone()))
                        .when(hunk.staged, |row| row.child(
                            h_flex().flex_none().gap(px(4.)).text_size(px(11.)).text_color(color(theme::GREEN))
                                .child(Icon::new(Lucide::Check).size(px(12.))).child("已暂存")
                        ))
                        .into_any_element(),
                );
                let shown = hunk.lines.len().min(MAX_FILE_LINES - drawn);
                for line in hunk.lines.iter().take(shown) {
                    body.push(diff_row(line, hunk.staged, mono.clone()));
                }
                if shown < hunk.lines.len() {
                    body.push(div().id(("review-truncated", file_index)).test_support().px_3().py_2().text_size(px(12.)).text_color(muted)
                        .child(format!("… 还有 {} 行", hunk.lines.len() - shown)).into_any_element());
                }
                drawn += hunk.lines.len();
                body.push(
                    h_flex()
                        .justify_end()
                        .gap(px(6.))
                        .px(px(16.))
                        .pt(px(8.))
                        .pb(px(14.))
                        .when(!hunk.staged, |row| row.child(
                            Button::new(("revert-hunk", file_index * 1000 + hunk_index))
                                .outline()
                                .xsmall()
                                .label("撤销这块")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.hunk_operation(file_index, hunk_index, cx, git::revert_hunk)
                                })),
                        ))
                        .child(
                            Button::new(("stage-hunk", file_index * 1000 + hunk_index))
                                .outline()
                                .xsmall()
                                .label(if hunk.staged { "取消暂存" } else { "暂存这块" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.hunk_operation(file_index, hunk_index, cx, git::toggle_stage_hunk)
                                })),
                        )
                        .into_any_element(),
                );
            }
            if file.unstaged_without_hunks() || file.staged_without_hunks() {
                body.push(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .when(file.unstaged_without_hunks(), |row| row.child(
                            Button::new(("revert-file", file_index))
                                .outline()
                                .xsmall()
                                .label("撤销")
                                .on_click(cx.listener(move |this, _, _, cx| this.file_operation(file_index, cx, git::revert_file))),
                        ))
                        .when(file.unstaged_without_hunks(), |row| row.child(
                            Button::new(("stage-file", file_index))
                                .outline()
                                .xsmall()
                                .label("暂存")
                                .on_click(cx.listener(move |this, _, _, cx| this.file_operation(file_index, cx, git::stage_file))),
                        ))
                        .when(file.staged_without_hunks(), |row| row.child(
                            Button::new(("unstage-file", file_index)).outline().xsmall().label("取消暂存")
                                .on_click(cx.listener(move |this, _, _, cx| this.file_operation(file_index, cx, git::unstage_file))),
                        ))
                        .into_any_element(),
                );
            }
        }

        v_flex()
            .w_full()
            .child(header)
            .children(body)
            .into_any_element()
    }
}

fn diff_row(line: &git::DiffLine, staged: bool, mono: SharedString) -> AnyElement {
    let (sign, background, foreground) = match line.kind {
        LineKind::Added => ("+", Some(theme::alpha(theme::GREEN, 0.11)), Some(color(theme::GREEN))),
        LineKind::Removed => ("-", Some(theme::alpha(theme::RED, 0.11)), Some(color(theme::RED))),
        LineKind::Context => (" ", None, None),
    };
    let number = |value: Option<u32>| value.map(|n| n.to_string()).unwrap_or_default();
    h_flex()
        .w_full()
        .opacity(if staged { 0.5 } else { 1. })
        .when_some(background, |this, background| this.bg(background))
        .font_family(mono)
        .text_size(px(12.5))
        .line_height(px(23.))
        .text_color(color(theme::TEXT_2))
        .child(div().w(px(42.)).flex_shrink_0().pr(px(10.)).text_right().text_color(color(theme::FAINT)).child(number(line.old_number)))
        .child(div().w(px(42.)).flex_shrink_0().pr(px(10.)).text_right().text_color(color(theme::FAINT)).child(number(line.new_number)))
        .child(div().w(px(18.)).flex_shrink_0().when_some(foreground, |this, color| this.text_color(color)).child(sign))
        .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden()
            .child(StyledText::new(line.text.clone()).with_highlights(diff_colors(&line.text))))
        .into_any_element()
}

fn diff_colors(line: &str) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let bytes = line.as_bytes();
    let mut offset = 0;
    let mut colors = Vec::new();
    while offset < bytes.len() {
        let start = offset;
        let byte = bytes[offset];
        offset += 1;
        let tone = if byte == b'/' && bytes.get(offset) == Some(&b'/') {
            offset = bytes.len();
            Some(theme::Tone::new(0x6b6b74, 0x8b8b93))
        } else if byte == b'"' {
            let mut escaped = false;
            let mut closed = false;
            while let Some(&part) = bytes.get(offset) {
                offset += 1;
                if part == b'"' && !escaped {
                    closed = true;
                    break;
                }
                escaped = part == b'\\' && !escaped;
            }
            closed.then_some(theme::Tone::new(0x98c379, 0x3f8a2a))
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            while bytes.get(offset).is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') {
                offset += 1;
            }
            let word = &line[start..offset];
            if matches!(word, "let" | "fn" | "pub" | "self" | "Self" | "impl" | "use" | "struct" | "mut" | "return"
                | "if" | "else" | "match" | "for" | "in" | "mod" | "const" | "async" | "await" | "move" | "where" | "enum"
                | "true" | "false" | "Some" | "None" | "Ok" | "Err" | "import" | "export" | "test" | "throw" | "new" | "while")
            {
                Some(theme::Tone::new(0xc79bf2, 0x8a3fd1))
            } else if byte.is_ascii_uppercase() {
                Some(theme::Tone::new(0xe5c07b, 0x9a6a00))
            } else if line[offset..].trim_start().starts_with(['(', '!']) {
                Some(theme::Tone::new(0x8ab4f8, 0x2b62c9))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(tone) = tone {
            colors.push((start..offset, HighlightStyle { color: Some(color(tone)), ..Default::default() }));
        }
    }
    colors
}

impl Render for ReviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(history) = self.render_history(cx) { return history; }
        self.step_jump(window, cx);
        if self.reviewer_revision != crate::extensions::library_change() {
            self.reviewers.clear();
            self.refresh(cx);
        }
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let file_count = self.changes.files.len();
        let staged_blocks = self.changes.staged_blocks();
        let unstaged_blocks = self.changes.unstaged_blocks();

        let summary = h_flex()
            .px(px(18.))
            .h(px(42.))
            .flex_none()
            .gap(px(10.))
            .text_size(px(13.))
            .child(div().text_color(muted).child(format!("{file_count} 个文件")))
            .child(line_counts(self.changes.additions(), self.changes.deletions()))
            .child(div().flex_1())
            .when(file_count > 0, |this| this.child(div().text_size(px(12.))
                .text_color(if staged_blocks > 0 { color(theme::GREEN) } else { muted })
                .child(if staged_blocks > 0 { format!("{staged_blocks} / {} 块已暂存", staged_blocks + unstaged_blocks) } else { "未暂存".into() })))
            .when(file_count > 0 && !self.reviewers.is_empty(), |this| {
                let reviewers = self.reviewers.clone();
                let panel = cx.entity().downgrade();
                this.child(Button::new("review-plugins").ghost().small().icon(Icon::new(Lucide::ScanEye)).label("审查")
                    .disabled(self.notes.as_ref().is_some_and(|notes| notes.comments.is_none()))
                    .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |mut menu, _, _| {
                        menu = menu.label("用哪个插件审查");
                        for offer in reviewers.clone() {
                            let panel = panel.clone();
                            let detail = format!("来自插件「{}」 · 只读要提交的改动", offer.plugin_name);
                            let title = offer.title.clone();
                            menu = menu.item(PopupMenuItem::element(move |_, _| h_flex().gap(px(8.)).items_start()
                                    .child(Icon::new(Lucide::ScanEye).size(px(14.)).mt(px(2.)))
                                    .child(v_flex().child(title.clone()).child(div().text_size(px(11.5)).text_color(color(theme::MUTED)).child(detail.clone()))))
                                .accessibility_label(offer.title.clone())
                                .on_click(move |_, _, cx| { panel.update(cx, |panel, cx| panel.run_review(offer.clone(), cx)).ok(); }));
                        }
                        menu
                    }))
            })
            .child(
                Button::new("refresh-review")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::RefreshCw))
                    .loading(self.loading)
                    .tooltip("刷新")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );

        let empty_text = if self.cwd.is_none() {
            Some("打开一个对话后，这里显示项目里的改动")
        } else if !self.is_repository && !self.loading {
            Some("这个项目不是 git 仓库")
        } else if file_count == 0 && !self.loading {
            Some("工作区是干净的")
        } else {
            None
        };

        let files: Vec<AnyElement> = (0..file_count)
            .map(|index| {
                let file = self.changes.files[index].clone();
                let flash = self.flash_alpha(&file.path, window, cx);
                self.render_file(index, &file, flash, cx)
            })
            .collect();
        let viewport = self.scroll_handle.bounds();
        let scroll_offset = self.scroll_handle.offset().y;
        let sticky_file = self.changes.files.iter().enumerate().find_map(|(index, file)| {
            let bounds = self.scroll_handle.bounds_for_item(index)?;
            let scrolled_top = bounds.top() + scroll_offset;
            let scrolled_bottom = bounds.bottom() + scroll_offset;
            if self.is_expanded(file) && scrolled_top < viewport.top() && scrolled_bottom > viewport.top() {
                let top = (scrolled_bottom - viewport.top() - px(FILE_HEADER_HEIGHT)).min(px(0.));
                let flash = self.flash_alpha(&file.path, window, cx);
                Some(div().id("sticky-review-file").absolute().left_0().right_0().top(top).occlude()
                    .child(self.render_file_header(index, file, flash, cx)))
            } else {
                None
            }
        });

        let footer = h_flex()
            .h(px(60.))
            .flex_none()
            .px(px(16.))
            .gap_2()
            .border_t_1()
            .border_color(color(theme::LINE_SOFT))
            .child(
                Button::new("revert-all")
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::Undo2))
                    .label("撤销全部")
                    .disabled(unstaged_blocks == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_revert_all(window, cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("stage-all")
                    .outline()
                    .small()
                    .label(if unstaged_blocks == 0 && staged_blocks > 0 { "取消全部暂存" } else { "暂存全部" })
                    .disabled(file_count == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_stage_all(cx))),
            )
            .child(
                Button::new("commit")
                    .primary()
                    .small()
                    .label("提交…")
                    .disabled(file_count == 0 && self.changes.staged_files == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.open_commit_dialog(window, cx))),
            );

        v_flex()
            .id("working-tree-review")
            .track_focus(&self.focus)
            .size_full()
            .children(self.render_review_tabs(cx))
            .when(self.has_review_tabs(), |panel| panel.child(h_flex().h(px(48.)).px(px(10.)).gap(px(6.)).flex_none()
                .child(Button::new("review-back-to-session").ghost().small().label("本次会话").on_click(cx.listener(|panel, _, _, cx| {
                    panel.open_history(crate::session::ChangeScope::Session, None, cx);
                })))
                .child(div().flex_1())
                .child(Button::new("close-worktree-review").ghost().xsmall().icon(Icon::new(Lucide::X)).tooltip("关闭审查")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ReviewEvent::Close))))))
            .child(summary)
            .when_some(self.error.clone(), |this, error| {
                this.child(div().px_4().py_2().text_size(px(12.)).text_color(color(theme::REMOVED)).child(error))
            })
            .child(
                div().relative().flex_1().min_h_0().overflow_hidden().child(v_flex()
                    .id("review-files")
                    .size_full()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .when_some(empty_text, |this, text| {
                        this.child(
                            v_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap(px(10.))
                                .text_size(px(13.5))
                                .text_color(muted)
                                .child(Icon::new(Lucide::CircleCheck).size(px(28.)).text_color(color(theme::GREEN)))
                                .child(text),
                        )
                    })
                    .children(self.render_notes(window, cx))
                    .children(files))
                    .children(sticky_file),
            )
            .when(self.is_repository, |this| this.child(footer))
            .into_any_element()
    }
}

pub fn line_counts(added: usize, removed: usize) -> impl IntoElement {
    h_flex()
        .gap(px(6.))
        .text_size(px(12.))
        .when(added > 0, |this| this.child(div().text_color(color(theme::GREEN)).child(format!("+{added}"))))
        .when(removed > 0, |this| this.child(div().text_color(color(theme::RED)).child(format!("-{removed}"))))
}
