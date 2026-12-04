//! The "改动" panel: unstaged changes of the active session's project, with
//! hunk-level stage and revert, and commit.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, EventEmitter, Focusable as _, HighlightStyle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, Task, Window,
    div, point, px,
};

use crate::git::{self, Changes, FileDiff, FileStatus, LineKind};
use crate::theme::{self, color};
use crate::widgets::entrance;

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
    is_repository: bool,
    changes: Changes,
    loading: bool,
    error: Option<String>,
    expanded: HashMap<String, bool>,
    scroll_handle: ScrollHandle,
    jump: Option<Jump>,
    flash: Option<(String, Instant)>,
    _refresh: Option<Task<()>>,
}

impl EventEmitter<ReviewEvent> for ReviewPanel {}

impl ReviewPanel {
    pub fn new() -> Self {
        ReviewPanel {
            cwd: None,
            is_repository: false,
            changes: Changes::default(),
            loading: false,
            error: None,
            expanded: HashMap::new(),
            scroll_handle: ScrollHandle::new(),
            jump: None,
            flash: None,
            _refresh: None,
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

    pub fn set_cwd(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.cwd == cwd {
            return;
        }
        self.cwd = cwd;
        self.changes = Changes::default();
        self.expanded.clear();
        self.refresh(cx);
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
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
                    (is_repository, changes)
                })
                .await;
            this.update(cx, |this, cx| {
                this.loading = false;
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
    fn step_jump(&mut self, window: &mut Window) {
        let Some(jump) = self.jump.as_mut() else {
            return;
        };
        window.request_animation_frame();
        if jump.scroll.is_none() {
            if jump.requested.elapsed() < JUMP_DELAY {
                return;
            }
            let index = self.changes.files.iter().position(|file| file.path == jump.path);
            let Some(item) = index.and_then(|index| self.scroll_handle.bounds_for_item(index)) else {
                self.jump = None;
                return;
            };
            let from = f32::from(self.scroll_handle.offset().y);
            let top_in_content = f32::from(item.origin.y - self.scroll_handle.bounds().origin.y) - from;
            let to = -top_in_content.clamp(0., f32::from(self.scroll_handle.max_offset().y));
            jump.scroll = Some((from, to, Instant::now()));
            self.flash = Some((jump.path.clone(), Instant::now()));
        }
        let Some((from, to, started)) = jump.scroll else {
            return;
        };
        let progress = entrance(Some(started), JUMP_SCROLL, window);
        self.scroll_handle.set_offset(point(px(0.), px(from + (to - from) * progress)));
        if progress >= 1. {
            self.jump = None;
        }
    }

    /// Accent wash on a file header: full for the first 40% of the flash, then fading out.
    fn flash_alpha(&self, path: &str, window: &mut Window) -> f32 {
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

    pub fn open_commit_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.changes.files.is_empty() && self.changes.staged_files == 0 {
            cx.emit(ReviewEvent::Message("没有可提交的改动".into()));
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("提交说明"));
        input.focus_handle(cx).focus(window, cx);
        let panel = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let input = input.clone();
            let panel = panel.clone();
            dialog.title("提交改动").child(Input::new(&input)).footer(
                DialogFooter::new()
                    .child(Button::new("cancel-commit").outline().label("取消").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("confirm-commit").primary().label("提交").on_click(move |_, window, cx| {
                        let message = input.read(cx).value().trim().to_string();
                        if message.is_empty() {
                            return;
                        }
                        panel.update(cx, |panel, cx| panel.commit(message, cx));
                        window.close_dialog(cx);
                    })),
            )
        });
    }

    fn commit(&mut self, message: String, cx: &mut Context<Self>) {
        self.run(cx, move |cwd| git::commit(cwd, &message).map(|hash| format!("已提交 {hash}")));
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
            let result = cx.background_spawn(async move { operation(&cwd) }).await;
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
                    body.push(div().px_3().py_2().text_size(px(12.)).text_color(muted).child("改动过多，剩余部分未显示").into_any_element());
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
                    body.push(div().px_3().py_2().text_size(px(12.)).text_color(muted)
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
        self.step_jump(window);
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
                let flash = self.flash_alpha(&file.path, window);
                self.render_file(index, &file, flash, cx)
            })
            .collect();
        let viewport = self.scroll_handle.bounds();
        let sticky_file = self.changes.files.iter().enumerate().find_map(|(index, file)| {
            let bounds = self.scroll_handle.bounds_for_item(index)?;
            if self.is_expanded(file) && bounds.top() < viewport.top() && bounds.bottom() > viewport.top() {
                let top = (bounds.bottom() - viewport.top() - px(FILE_HEADER_HEIGHT)).min(px(0.));
                let flash = self.flash_alpha(&file.path, window);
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
            .size_full()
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
                    .children(files))
                    .children(sticky_file),
            )
            .when(self.is_repository, |this| this.child(footer))
    }
}

pub fn line_counts(added: usize, removed: usize) -> impl IntoElement {
    h_flex()
        .gap(px(6.))
        .text_size(px(12.))
        .when(added > 0, |this| this.child(div().text_color(color(theme::GREEN)).child(format!("+{added}"))))
        .when(removed > 0, |this| this.child(div().text_color(color(theme::RED)).child(format!("-{removed}"))))
}
