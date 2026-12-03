//! The "改动" panel: unstaged changes of the active session's project, with
//! hunk-level stage and revert, and commit.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, EventEmitter, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div, px,
};

use crate::git::{self, Changes, FileDiff, FileStatus, LineKind};
use crate::theme::{self, color};
use crate::timeline::line_counts;

/// Files with more changed lines start collapsed.
const AUTO_EXPAND_LINES: usize = 400;
/// Upper bound on diff lines drawn per file.
const MAX_FILE_LINES: usize = 2000;

pub enum ReviewEvent {
    Message(SharedString),
}

pub struct ReviewPanel {
    cwd: Option<PathBuf>,
    is_repository: bool,
    changes: Changes,
    loading: bool,
    error: Option<String>,
    expanded: HashMap<String, bool>,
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
            _refresh: None,
        }
    }

    pub fn file_count(&self) -> usize {
        self.changes.files.len()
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
        let count = self.changes.files.len();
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

    fn render_file(&self, file_index: usize, file: &FileDiff, cx: &mut Context<Self>) -> AnyElement {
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

        let header = h_flex()
            .id(("file", file_index))
            .px_3()
            .py_2()
            .gap_2()
            .cursor_pointer()
            .hover(|style| style.bg(color(theme::SUBTLE)))
            .child(Icon::new(if expanded { Lucide::ChevronDown } else { Lucide::ChevronRight }).size_3p5().text_color(muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(mono.clone())
                    .text_size(px(12.5))
                    .child(file.path.clone()),
            )
            .when_some(tag, |this, tag| {
                this.child(
                    div()
                        .px_1p5()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(color(theme::ADDED))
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
            }));

        let mut body: Vec<AnyElement> = Vec::new();
        if expanded {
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
                    div()
                        .px_3()
                        .py_1()
                        .bg(color(theme::SUBTLE))
                        .font_family(mono.clone())
                        .text_size(px(12.))
                        .text_color(color(theme::STEEL))
                        .child(hunk.header.clone())
                        .into_any_element(),
                );
                for line in hunk.lines.iter().take(MAX_FILE_LINES - drawn) {
                    body.push(diff_row(line, mono.clone(), muted));
                }
                drawn += hunk.lines.len();
                body.push(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .child(
                            Button::new(("revert-hunk", file_index * 1000 + hunk_index))
                                .outline()
                                .xsmall()
                                .label("撤销这块")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.hunk_operation(file_index, hunk_index, cx, git::revert_hunk)
                                })),
                        )
                        .child(
                            Button::new(("stage-hunk", file_index * 1000 + hunk_index))
                                .outline()
                                .xsmall()
                                .label("暂存这块")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.hunk_operation(file_index, hunk_index, cx, git::stage_hunk)
                                })),
                        )
                        .into_any_element(),
                );
            }
            if file.hunks.is_empty() {
                body.push(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .child(
                            Button::new(("revert-file", file_index))
                                .outline()
                                .xsmall()
                                .label("撤销")
                                .on_click(cx.listener(move |this, _, _, cx| this.file_operation(file_index, cx, git::revert_file))),
                        )
                        .child(
                            Button::new(("stage-file", file_index))
                                .outline()
                                .xsmall()
                                .label("暂存")
                                .on_click(cx.listener(move |this, _, _, cx| this.file_operation(file_index, cx, git::stage_file))),
                        )
                        .into_any_element(),
                );
            }
        }

        v_flex()
            .w_full()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(header)
            .children(body)
            .into_any_element()
    }
}

fn diff_row(line: &git::DiffLine, mono: SharedString, muted: gpui_kit::Hsla) -> AnyElement {
    let (sign, background, foreground) = match line.kind {
        LineKind::Added => ("+", Some(color(theme::ADDED_BG)), Some(color(theme::ADDED))),
        LineKind::Removed => ("-", Some(color(theme::REMOVED_BG)), Some(color(theme::REMOVED))),
        LineKind::Context => (" ", None, None),
    };
    let number = |value: Option<u32>| value.map(|n| n.to_string()).unwrap_or_default();
    h_flex()
        .w_full()
        .when_some(background, |this, background| this.bg(background))
        .font_family(mono)
        .text_size(px(12.))
        .line_height(px(19.))
        .child(div().w(px(40.)).flex_shrink_0().pr_2().text_right().text_color(muted).child(number(line.old_number)))
        .child(div().w(px(40.)).flex_shrink_0().pr_2().text_right().text_color(muted).child(number(line.new_number)))
        .child(div().w(px(14.)).flex_shrink_0().when_some(foreground, |this, color| this.text_color(color)).child(sign))
        .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().child(line.text.clone()))
        .into_any_element()
}

impl Render for ReviewPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let file_count = self.changes.files.len();

        let summary = h_flex()
            .px_4()
            .h(px(40.))
            .gap_2()
            .text_size(px(13.))
            .border_b_1()
            .border_color(theme.border)
            .child(div().text_color(muted).child(format!("{file_count} 个文件")))
            .child(line_counts(self.changes.additions(), self.changes.deletions()))
            .child(div().flex_1())
            .when(self.changes.staged_files > 0, |this| {
                this.child(div().text_color(muted).text_size(px(12.)).child(format!("已暂存 {} 个", self.changes.staged_files)))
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
            Some("没有未暂存的改动")
        } else {
            None
        };

        let files: Vec<AnyElement> =
            (0..file_count).map(|index| self.render_file(index, &self.changes.files[index].clone(), cx)).collect();

        let footer = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("revert-all")
                    .outline()
                    .small()
                    .label("撤销全部")
                    .disabled(file_count == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_revert_all(window, cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("stage-all")
                    .outline()
                    .small()
                    .label("暂存全部")
                    .disabled(file_count == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.run(cx, |cwd| git::stage_all(cwd).map(|_| String::new())))),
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
            .bg(color(theme::PANEL))
            .child(summary)
            .when_some(self.error.clone(), |this, error| {
                this.child(div().px_4().py_2().text_size(px(12.)).text_color(color(theme::REMOVED)).child(error))
            })
            .child(
                v_flex()
                    .id("review-files")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when_some(empty_text, |this, text| {
                        this.child(div().p_6().text_size(px(13.)).text_color(muted).child(text))
                    })
                    .children(files),
            )
            .when(self.is_repository, |this| this.child(footer))
    }
}
