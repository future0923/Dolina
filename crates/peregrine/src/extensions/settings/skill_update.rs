use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{button::ButtonVariants as _, checkbox::Checkbox};

use super::*;
use crate::extensions::{FileChange, Skill, SkillFileChange, SkillSource, SkillUpdate};
use crate::git::{FileDiff, LineKind};

const ACK: &str = "我看过上面的脚本改动";

pub(super) fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn time_label(seconds: u64, format: &str) -> String {
    chrono::DateTime::from_timestamp(seconds as i64, 0)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format(format)
                .to_string()
        })
        .unwrap_or_default()
}

fn repo_label(repo: &str) -> &str {
    repo.strip_prefix("https://github.com/").unwrap_or(repo)
}

pub(super) fn metadata(source: &SkillSource, cx: &App) -> AnyElement {
    let status = source
        .update
        .as_ref()
        .map(|update| {
            let day = time_label(update.committed_at, "%-m 月 %-d 日");
            format!(
                "上游 {day}{}",
                if update.removed {
                    "删除了这个技能"
                } else {
                    "有更新"
                }
            )
        })
        .or_else(|| {
            if source.check_failed {
                Some("上次检查失败".into())
            } else {
                source.checked_head.as_ref().map(|_| {
                    format!(
                        "{} 检查过，已是最新",
                        time_label(source.checked_at / 1000, "%-m 月 %-d 日 %H:%M")
                    )
                })
            }
        });
    let mono = crate::timeline::mono(cx);
    h_flex()
        .min_w_0()
        .flex_wrap()
        .gap_x(px(6.))
        .gap_y(px(2.))
        .text_size(px(12.))
        .text_color(color(theme::FAINT))
        .child(
            div()
                .max_w_full()
                .font_family(mono.clone())
                .text_size(px(11.5))
                .truncate()
                .child(repo_label(&source.repo).to_owned()),
        )
        .child(
            div()
                .font_family(mono)
                .text_size(px(11.5))
                .child(short_sha(&source.sha).to_owned()),
        )
        .when_some(status, |line, status| {
            line.child(
                div()
                    .max_w_full()
                    .text_color(color(if source.update.is_some() {
                        theme::ACCENT_TEXT
                    } else {
                        theme::FAINT
                    }))
                    .child(status),
            )
        })
        .into_any_element()
}

pub(super) fn removed_badge() -> AnyElement {
    tag(
        "上游已删除",
        theme::ACCENT_TEXT,
        Some(IconName::TriangleAlert),
    )
    .into_any_element()
}

pub(super) fn entry(
    skill: &Skill,
    toggle: &FocusHandle,
    heading: &FocusHandle,
    data: &Path,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let id = SharedString::from(format!("skill-update-{}", skill.id));
    let focus = window
        .use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle())
        .read(cx)
        .clone()
        .tab_stop(true);
    let removed = skill
        .source
        .as_ref()
        .and_then(|source| source.update.as_ref())
        .is_some_and(|update| update.removed);
    let skill = skill.clone();
    let (trigger, toggle, heading, data) = (
        focus.clone(),
        toggle.clone(),
        heading.clone(),
        data.to_owned(),
    );
    let open = move |window: &mut Window, cx: &mut App| {
        window.focus(&trigger, cx);
        open_dialog(
            skill.clone(),
            toggle.clone(),
            heading.clone(),
            data.clone(),
            window,
            cx,
        );
    };
    let key = open.clone();
    action(
        id,
        Some(if removed {
            IconName::TriangleAlert
        } else {
            IconName::RefreshCw
        }),
        if removed { "查看" } else { "查看更新" },
        false,
    )
    .track_focus(&focus)
    .on_click(move |_, window, cx| open(window, cx))
    .on_key_down(move |event, window, cx| {
        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
            cx.stop_propagation();
            key(window, cx);
        }
    })
    .into_any_element()
}

fn open_dialog(
    skill: Skill,
    toggle: FocusHandle,
    heading: FocusHandle,
    data: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(source) = skill.source.clone() else {
        return;
    };
    let Some(update) = source.update.clone() else {
        return;
    };
    let view = cx.new(|cx| UpdateDialog {
        focus: cx.focus_handle(),
        toggle,
        heading,
        skill,
        source,
        update,
        data,
        preview: None,
        files: Vec::new(),
        error: None,
        save_error: None,
        opened: BTreeMap::new(),
        sequence: 0,
        scroll: ScrollHandle::new(),
        acknowledged: false,
        saving: false,
        closed: false,
    });
    let child = view.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        let cancel = child.downgrade();
        dialog
            .centered()
            .width(px(
                (f32::from(window.viewport_size().width) - 40.).clamp(260., 580.)
            ))
            .entrance(DialogEntrance::Fade)
            .close_button(false)
            .p_0()
            .rounded(px(16.))
            .bg(color(theme::DIALOG))
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| {
                cancel
                    .update(cx, |dialog, _| {
                        if dialog.saving {
                            return false;
                        }
                        dialog.closed = true;
                        true
                    })
                    .unwrap_or(true)
            })
            .child(child.clone())
    });
    window.defer(cx, move |window, cx| {
        view.update(cx, |dialog, cx| {
            if !dialog.closed {
                window.focus(&dialog.focus, cx);
                if !dialog.update.removed {
                    dialog.load(window, cx);
                }
            }
        })
    });
}

#[derive(Clone, Copy)]
enum Save {
    Update,
    Keep,
    Remove,
}

struct UpdateDialog {
    focus: FocusHandle,
    toggle: FocusHandle,
    heading: FocusHandle,
    skill: Skill,
    source: SkillSource,
    update: SkillUpdate,
    data: PathBuf,
    preview: Option<Arc<catalog::SkillPreview>>,
    files: Vec<(SkillFileChange, Option<FileDiff>)>,
    error: Option<String>,
    save_error: Option<String>,
    opened: BTreeMap<usize, (bool, usize)>,
    sequence: usize,
    scroll: ScrollHandle,
    acknowledged: bool,
    saving: bool,
    closed: bool,
}

impl UpdateDialog {
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        window.focus(&self.focus, cx);
        cx.notify();
        let skill = self.skill.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let preview = catalog::preview_skill_update(&skill)?;
                    let files = preview
                        .files
                        .iter()
                        .map(|diff| {
                            (
                                diff.file.clone(),
                                diff.patch.as_deref().and_then(|patch| {
                                    crate::git::parse_diff(patch).into_iter().next()
                                }),
                            )
                        })
                        .collect();
                    Ok::<_, String>((Arc::new(preview), files))
                })
                .await;
            let _ = this.update(cx, |dialog, cx| {
                if dialog.closed {
                    return;
                }
                match result {
                    Ok((preview, files)) => {
                        dialog.preview = Some(preview);
                        dialog.files = files;
                    }
                    Err(error) => dialog.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn has_scripts(&self) -> bool {
        self.files.iter().any(|(file, _)| file.script)
    }

    fn can_update(&self) -> bool {
        self.preview.is_some() && !self.saving && (!self.has_scripts() || self.acknowledged)
    }

    fn save(&mut self, save: Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed || self.saving || (matches!(save, Save::Update) && !self.can_update()) {
            return;
        }
        self.saving = true;
        self.save_error = None;
        cx.notify();
        let skill = self.skill.clone();
        let data = self.data.clone();
        let preview = self.preview.clone();
        let acknowledged = self.acknowledged;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match save {
                        Save::Update => {
                            preview
                                .ok_or("技能更新预览已失效")?
                                .apply(&data, &skill, acknowledged)
                        }
                        Save::Keep | Save::Remove => catalog::resolve_removed_skill(
                            &data,
                            &skill,
                            matches!(save, Save::Remove),
                        ),
                    }
                })
                .await;
            let _ = this.update_in(cx, |dialog, window, cx| {
                dialog.saving = false;
                match result {
                    Ok(()) => {
                        dialog.closed = true;
                        window.close_dialog(cx);
                        let focus = if matches!(save, Save::Remove) {
                            &dialog.heading
                        } else {
                            &dialog.toggle
                        };
                        window.focus(focus, cx);
                        with_workspace(window, cx);
                        let name = &dialog.skill.name;
                        let text = match save {
                            Save::Update => format!("已更新技能 {name}"),
                            Save::Keep => format!("已把 {name} 保留为本地技能"),
                            Save::Remove => format!("已移除技能 {name}"),
                        };
                        window.push_notification(text, cx);
                    }
                    Err(error) => {
                        dialog.save_error = Some(error);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn source_card(&self, mono: &SharedString) -> Div {
        let title = format!(
            "{} → {}",
            short_sha(&self.source.sha),
            short_sha(&self.update.sha)
        );
        let time = time_label(self.update.committed_at, "%-m 月 %-d 日 %H:%M");
        frame()
            .child(source_row(
                IconName::GitBranch,
                div()
                    .font_family(mono.clone())
                    .child(repo_label(&self.source.repo).to_owned()),
                div()
                    .font_family(mono.clone())
                    .child(self.source.path.clone()),
            ))
            .child(
                source_row(
                    IconName::GitCommitHorizontal,
                    div().child(self.update.subject.clone()),
                    h_flex()
                        .flex_wrap()
                        .gap(px(5.))
                        .child(div().font_family(mono.clone()).child(title))
                        .child(format!("· {time} 提交")),
                )
                .border_t_1()
                .border_color(color(theme::LINE_SOFT)),
            )
    }

    fn file_row(
        &self,
        index: usize,
        file: &SkillFileChange,
        diff: Option<&FileDiff>,
        mono: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let deleted = file.change == FileChange::Deleted;
        let can_open = self.preview.is_some() && !deleted;
        let (expanded, epoch) = self
            .opened
            .get(&index)
            .copied()
            .unwrap_or((file.path == "SKILL.md" || file.script, 0));
        let (label, tint) = change_label(file.change);
        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .min_w_0()
            .child(
                h_flex()
                    .w(px(12.))
                    .flex_none()
                    .text_color(color(theme::MUTED))
                    .when(can_open, |row| {
                        row.child(
                            Icon::new(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(12.)),
                        )
                    }),
            )
            .child(
                Icon::new(if file.script {
                    IconName::SquareTerminal
                } else {
                    IconName::FileText
                })
                .flex_none()
                .size(px(14.))
                .text_color(color(if file.script {
                    theme::ACCENT_TEXT
                } else {
                    theme::MUTED
                })),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(deleted, |path| path.line_through())
                    .font_family(mono.clone())
                    .text_color(color(if deleted { theme::MUTED } else { theme::TEXT_2 }))
                    .child(file.path.clone()),
            )
            .child(tag(label, tint, None))
            .when(file.script, |row| {
                row.child(tag(
                    "脚本",
                    theme::ACCENT_TEXT,
                    Some(IconName::TriangleAlert),
                ))
            })
            .child(div().flex_1())
            .when_some(diff, |row, diff| {
                row.child(crate::review::line_counts(diff.additions, diff.deletions))
            });
        let row = v_flex().when(index > 0, |row| {
            row.border_t_1().border_color(color(theme::LINE_SOFT))
        });
        if !can_open {
            return row.child(header.px(px(12.)).h(px(38.))).into_any_element();
        }
        let row = row.child(
            Button::new(("skill-diff-toggle", index))
                .ghost()
                .w_full()
                .h(px(38.))
                .px(px(12.))
                .rounded_none()
                .aria_expanded(expanded)
                .accessibility_label(format!(
                    "{}，{label}，{}改动",
                    file.path,
                    if expanded { "收起" } else { "展开" }
                ))
                .child(header)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sequence += 1;
                    this.opened.insert(index, (!expanded, this.sequence));
                    cx.notify();
                })),
        );
        if !expanded && epoch == 0 {
            return row.into_any_element();
        }
        let (body, height) = diff_body(index, diff, mono);
        if epoch == 0 || cx.reduce_motion() {
            return row.when(expanded, |row| row.child(body)).into_any_element();
        }
        row.child(
            body.with_animation(
                ("skill-diff-expand", epoch),
                Animation::new(Duration::from_millis(260))
                    .with_easing(|t| crate::timeline::ease(t, [0.2, 0.8, 0.2, 1.])),
                move |body, progress| {
                    body.h(px(height * if expanded { progress } else { 1. - progress }))
                },
            ),
        )
        .into_any_element()
    }

    fn changes(&self, mono: &SharedString, cx: &mut Context<Self>) -> Div {
        let cached = self.update.files.as_deref().unwrap_or_default();
        let files: Vec<_> = if self.preview.is_some() {
            self.files
                .iter()
                .map(|(file, diff)| (file, diff.as_ref()))
                .collect()
        } else {
            cached.iter().map(|file| (file, None)).collect()
        };
        let scripts: Vec<_> = files
            .iter()
            .filter_map(|(file, _)| file.script.then_some(*file))
            .collect();
        let count = if self.preview.is_none() && self.update.files.is_none() {
            String::new()
        } else if scripts.is_empty() {
            format!("{} 个文件", files.len())
        } else {
            format!("{} 个文件，含 {} 个脚本", files.len(), scripts.len())
        };
        let files_list = frame()
            .children(
                files
                    .iter()
                    .enumerate()
                    .map(|(index, (file, diff))| self.file_row(index, file, *diff, mono, cx)),
            )
            .when_some(self.error.clone(), |list, error| {
                list.child(
                    h_flex()
                        .gap(px(10.))
                        .p(px(10.))
                        .border_t_1()
                        .border_color(color(theme::LINE_SOFT))
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(14.))
                                .flex_none()
                                .text_color(color(theme::RED)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(3.))
                                .text_size(px(12.5))
                                .child("没能读取改动")
                                .child(paragraph(format!("{error}。已安装的版本照常使用。"))),
                        )
                        .child(
                            Button::new("skill-update-retry")
                                .outline()
                                .label("重试")
                                .icon(IconName::RefreshCw)
                                .on_click(
                                    cx.listener(|dialog, _, window, cx| dialog.load(window, cx)),
                                ),
                        ),
                )
            })
            .when(self.preview.is_none() && self.error.is_none(), |list| {
                list.child(
                    div()
                        .id("skill-update-loading")
                        .test_support()
                        .px(px(12.))
                        .py(px(12.))
                        .text_size(px(12.5))
                        .border_t_1()
                        .border_color(color(theme::LINE_SOFT))
                        .child(crate::running_feedback::running_label(
                            "skill-update-progress",
                            "正在读取这些文件的改动…",
                        )),
                )
            });
        v_flex()
            .gap(px(10.))
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .text_size(px(12.5))
                            .text_color(color(theme::MUTED))
                            .child("改动的文件")
                            .child(div().text_color(color(theme::FAINT)).child(count)),
                    )
                    .child(files_list),
            )
            .child(inline_note(
                IconName::Shield,
                "只替换 Peregrine 里的副本，启用状态和生效范围不变。读取和更新都不会运行脚本。",
                false,
            ))
            .when(!scripts.is_empty(), |body| {
                let has = |change| scripts.iter().any(|file| file.change == change);
                let verbs = match (has(FileChange::Added), has(FileChange::Modified)) {
                    (true, true) => "新增和修改",
                    (true, false) => "新增",
                    _ => "修改",
                };
                let names = scripts
                    .iter()
                    .map(|file| file.path.as_str())
                    .collect::<Vec<_>>()
                    .join("、");
                body.child(inline_note(
                    IconName::Terminal,
                    format!(
                        "这次{verbs}了脚本 {names}。Agent 按技能说明调用时，会在你的电脑上运⁠行⁠它。"
                    ),
                    true,
                ))
                .child(
                    Checkbox::new("skill-update-ack")
                        .checked(self.acknowledged)
                        .disabled(self.preview.is_none() || self.saving)
                        .accessibility_label(ACK)
                        .text_size(px(13.))
                        .label(ACK)
                        .on_change(cx.listener(|dialog, checked, _, cx| {
                            dialog.acknowledged = *checked;
                            cx.notify();
                        })),
                )
            })
    }
}

impl Render for UpdateDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let removed = self.update.removed;
        let mono = crate::timeline::mono(cx);
        let body = if removed {
            inline_note(
                IconName::FileText,
                "Peregrine 里的副本还在，Agent 现在仍能使用。保留后它变成本地技能，不再检查上游更新。移除会删掉这份副本，已有对话不受影响。",
                false,
            )
        } else {
            self.changes(&mono, cx)
        };
        v_flex()
            .id("skill-update-dialog")
            .test_support()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|dialog, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter"
                    && (event.keystroke.modifiers.platform || event.keystroke.modifiers.control)
                    && !dialog.update.removed
                {
                    cx.stop_propagation();
                    dialog.save(Save::Update, window, cx);
                }
            }))
            .child(
                h_flex()
                    .gap(px(8.))
                    .px(px(18.))
                    .pt(px(18.))
                    .pb(px(12.))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        Icon::new(if removed {
                            IconName::TriangleAlert
                        } else {
                            IconName::RefreshCw
                        })
                        .size(px(16.))
                        .flex_none(),
                    )
                    .child(format!(
                        "{}技能「{}」",
                        if removed { "上游删除了" } else { "更新" },
                        self.skill.name
                    )),
            )
            .child(
                v_flex()
                    .id("skill-update-body")
                    .test_support()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .max_h(px(
                        (f32::from(window.viewport_size().height) - 153.).max(90.)
                    ))
                    .px(px(18.))
                    .pb(px(6.))
                    .child(
                        v_flex()
                            .flex_none()
                            .gap(px(10.))
                            .child(self.source_card(&mono))
                            .child(body)
                            .when_some(self.save_error.clone(), |body, error| {
                                body.child(paragraph(error).text_color(color(theme::RED)))
                            }),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(8.))
                    .px(px(18.))
                    .pt(px(14.))
                    .pb(px(16.))
                    .border_t_1()
                    .border_color(color(theme::LINE_SOFT))
                    .child(
                        Button::new("skill-update-cancel")
                            .outline()
                            .label("取消")
                            .disabled(self.saving)
                            .on_click(cx.listener(|dialog, _, window, cx| {
                                dialog.closed = true;
                                window.close_dialog(cx);
                            })),
                    )
                    .when(removed, |footer| {
                        footer
                            .child(
                                Button::new("skill-update-keep")
                                    .outline()
                                    .label("保留副本")
                                    .disabled(self.saving)
                                    .on_click(cx.listener(|dialog, _, window, cx| {
                                        dialog.save(Save::Keep, window, cx)
                                    })),
                            )
                            .child(
                                Button::new("skill-update-remove")
                                    .danger()
                                    .label("移除技能")
                                    .disabled(self.saving)
                                    .on_click(cx.listener(|dialog, _, window, cx| {
                                        dialog.save(Save::Remove, window, cx)
                                    })),
                            )
                    })
                    .when(!removed, |footer| {
                        footer.child(
                            Button::new("skill-update-confirm")
                                .primary()
                                .disabled(!self.can_update())
                                .accessibility_label("确认更新")
                                .child(
                                    h_flex()
                                        .gap(px(6.))
                                        .child(if self.saving {
                                            "正在更新…"
                                        } else {
                                            "确认更新"
                                        })
                                        .child(div().text_size(px(11.)).opacity(0.65).child("⌘↵")),
                                )
                                .on_click(cx.listener(|dialog, _, window, cx| {
                                    dialog.save(Save::Update, window, cx)
                                })),
                        )
                    }),
            )
    }
}

fn frame() -> Div {
    v_flex()
        .rounded(px(10.))
        .border_1()
        .border_color(color(theme::LINE_SOFT))
        .bg(color(theme::DIALOG_FIELD))
        .overflow_hidden()
}

fn source_row(icon: IconName, title: impl IntoElement, subtitle: impl IntoElement) -> Div {
    h_flex()
        .min_h(px(50.))
        .px(px(12.))
        .py(px(9.))
        .gap(px(12.))
        .child(
            h_flex()
                .size(px(32.))
                .flex_none()
                .justify_center()
                .rounded(px(8.))
                .bg(color(theme::RAISED))
                .text_color(color(theme::MUTED))
                .child(Icon::new(icon).size(px(16.))),
        )
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .gap(px(3.))
                .text_size(px(13.5))
                .child(title)
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(color(theme::MUTED))
                        .child(subtitle),
                ),
        )
}

fn change_label(change: FileChange) -> (&'static str, theme::Tone) {
    match change {
        FileChange::Added => ("新增", theme::GREEN),
        FileChange::Modified => ("修改", theme::MUTED),
        FileChange::Deleted => ("删除", theme::RED),
    }
}

fn tag(label: &'static str, tint: theme::Tone, icon: Option<IconName>) -> Div {
    h_flex()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .gap(px(4.))
        .rounded(px(6.))
        .bg(theme::alpha(tint, 0.10))
        .text_size(px(11.))
        .text_color(color(tint))
        .when_some(icon, |tag, icon| tag.child(Icon::new(icon).size(px(10.))))
        .child(label)
}

fn diff_body(
    index: usize,
    diff: Option<&FileDiff>,
    mono: &SharedString,
) -> (gpui_kit::Stateful<Div>, f32) {
    let mut rows = Vec::new();
    if let Some(diff) = diff {
        'hunks: for hunk in &diff.hunks {
            rows.push(diff_line("", "", &hunk.header, None, true));
            for line in &hunk.lines {
                if rows.len() >= 400 {
                    rows.push(diff_line("", "", "改动过多，剩余部分未显示", None, true));
                    break 'hunks;
                }
                let number = line
                    .new_number
                    .or(line.old_number)
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                let (sign, tint) = match line.kind {
                    LineKind::Added => ("+", Some(theme::GREEN)),
                    LineKind::Removed => ("-", Some(theme::RED)),
                    LineKind::Context => (" ", None),
                };
                rows.push(diff_line(&number, sign, &line.text, tint, false));
            }
        }
    }
    if rows.is_empty() {
        let message = match diff {
            Some(diff) if diff.binary => "二进制文件",
            Some(_) => "文件内容无文本差异",
            None => "改动过大，无法显示文本差异",
        };
        rows.push(diff_line("", "", message, None, true));
    }
    let height = rows.len() as f32 * 20. + 11.;
    (
        div()
            .id(("skill-diff-body", index))
            .overflow_x_scroll()
            .overflow_y_hidden()
            .border_t_1()
            .border_color(color(theme::LINE_SOFT))
            .font_family(mono.clone())
            .text_size(px(12.))
            .min_w_0()
            .w_full()
            .child(v_flex().min_w_full().pt(px(4.)).pb(px(6.)).children(rows)),
        height,
    )
}

fn diff_line(
    number: &str,
    sign: &str,
    text: &str,
    tint: Option<theme::Tone>,
    heading: bool,
) -> Div {
    h_flex()
        .h(px(20.))
        .min_w_full()
        .pr(px(12.))
        .whitespace_nowrap()
        .when_some(tint, |row, tint| row.bg(theme::alpha(tint, 0.11)))
        .when(heading, |row| {
            row.bg(theme::alpha(theme::SLATE, 0.06))
                .text_color(color(theme::SLATE))
        })
        .child(
            div()
                .w(px(34.))
                .flex_none()
                .pr(px(8.))
                .text_right()
                .text_color(color(theme::FAINT))
                .child(number.to_owned()),
        )
        .child(
            div()
                .w(px(18.))
                .flex_none()
                .text_color(color(tint.unwrap_or(theme::TEXT_2)))
                .child(sign.to_owned()),
        )
        .child(div().flex_none().child(text.replace('\t', "    ")))
}
