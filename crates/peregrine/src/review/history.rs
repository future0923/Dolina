use std::collections::{BTreeMap, HashMap};

use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::{
    App, ClipboardItem, Entity, Focusable as _, FontWeight, KeyDownEvent, WeakEntity,
    linear_color_stop, linear_gradient,
};

use super::*;
use crate::session::ChangeScope;
use crate::workspace::Workspace;

const INLINE_FILES: usize = 3;
const INLINE_LINES: usize = 30;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Tab {
    scope: Option<ChangeScope>,
    path: Option<String>,
}

#[derive(Default)]
pub(super) struct ReviewHistory {
    tabs: Vec<Tab>,
    selected: Option<Tab>,
    folds: HashMap<Tab, HashMap<String, bool>>,
    scroll: ScrollHandle,
    tab_scroll: ScrollHandle,
    notes: BTreeMap<NoteKey, Note>,
    notes_file: Option<PathBuf>,
    main: Option<Result<Changes, String>>,
    main_task: Option<Task<()>>,
}

type NoteKey = (ChangeScope, String, usize, usize, String);

#[cfg(target_os = "macos")]
struct IsolatedReview {
    evidence: String,
    exported: bool,
    working: bool,
    applied: bool,
    output: Option<(String, bool)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Note {
    label: String,
    location: String,
    code: String,
    text: String,
}

fn counts(files: &[FileDiff]) -> (usize, usize) {
    files.iter().fold((0, 0), |(add, del), file| {
        (add + file.additions, del + file.deletions)
    })
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn scope_label(session: &Session, scope: Option<ChangeScope>) -> SharedString {
    match scope {
        None => "未提交改动".into(),
        Some(ChangeScope::Session) => "本次会话".into(),
        Some(ChangeScope::Main) => "与 main 比较".into(),
        #[cfg(target_os = "macos")]
        Some(ChangeScope::Isolated) => "独立副本".into(),
        Some(scope) => session
            .review_sources()
            .into_iter()
            .find(|(source, _)| *source == scope)
            .map_or_else(|| "本轮改动".into(), |(_, label)| label),
    }
}

impl ReviewPanel {
    fn select_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.history.notes_file.is_none()
            && let Some((_, folder)) = self
                .session
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .and_then(|session| session.read(cx).change_snapshots())
        {
            let path = folder.join("notes.json");
            if let Ok(file) = std::fs::File::open(&path)
                && let Ok(notes) = serde_json::from_reader::<_, Vec<(NoteKey, Note)>>(file)
            {
                self.history.notes.extend(notes);
            }
            self.history.notes_file = Some(path);
        }
        if tab.scope == Some(ChangeScope::Main)
            && self.history.selected.as_ref() != Some(&tab)
            && let Some((cwd, folder)) = self
                .session
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .and_then(|session| session.read(cx).change_snapshots())
        {
            self.history.main = None;
            self.history.main_task = Some(cx.spawn(async move |panel, cx| {
                let result = cx
                    .background_spawn(async move {
                        git::snapshots::Snapshots::open(&cwd, &folder)?.against_main()
                    })
                    .await;
                panel
                    .update(cx, |panel, cx| {
                        panel.history.main = Some(result);
                        cx.notify();
                    })
                    .ok();
            }));
        }
        let index = if let Some(index) = self.history.tabs.iter().position(|open| *open == tab) {
            index
        } else {
            self.history.tabs.push(tab.clone());
            self.history.tabs.len() - 1
        };
        if self.history.selected.as_ref() != Some(&tab) {
            self.history.selected = Some(tab);
            self.history.scroll = ScrollHandle::new();
        }
        self.history.tab_scroll.scroll_to_item(index);
        cx.notify();
    }

    fn save_notes(&self, cx: &mut Context<Self>) {
        let Some(path) = &self.history.notes_file else {
            return;
        };
        let result = (|| -> Result<(), String> {
            let folder = path.parent().ok_or("找不到批注目录")?;
            std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
            let mut file =
                tempfile::NamedTempFile::new_in(folder).map_err(|error| error.to_string())?;
            let notes = self.history.notes.iter().collect::<Vec<_>>();
            serde_json::to_writer(file.as_file_mut(), &notes).map_err(|error| error.to_string())?;
            file.persist(path).map_err(|error| error.to_string())?;
            Ok(())
        })();
        if let Err(error) = result {
            cx.emit(ReviewEvent::Message(
                format!("无法保存批注：{error}").into(),
            ));
        }
    }

    pub(crate) fn open_history(
        &mut self,
        scope: ChangeScope,
        path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.select_tab(
            Tab {
                scope: Some(scope),
                path,
            },
            cx,
        );
    }

    pub(crate) fn show_worktree(&mut self, cx: &mut Context<Self>) {
        if !self.history.tabs.is_empty() {
            self.select_tab(
                Tab {
                    scope: None,
                    path: None,
                },
                cx,
            );
        }
    }

    pub(crate) fn has_review_tabs(&self) -> bool {
        !self.history.tabs.is_empty()
    }

    pub(crate) fn focus_panel(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn close_tab(&mut self, tab: &Tab, cx: &mut Context<Self>) {
        let Some(index) = self.history.tabs.iter().position(|open| open == tab) else {
            return;
        };
        self.history.tabs.remove(index);
        self.history.folds.remove(tab);
        if self.history.selected.as_ref() == Some(tab) {
            self.history.selected = None;
            if let Some(next) = self
                .history
                .tabs
                .get(index)
                .or_else(|| self.history.tabs.last())
                .cloned()
            {
                self.select_tab(next, cx);
            } else {
                cx.emit(ReviewEvent::Close);
            }
        }
        cx.notify();
    }

    pub(super) fn render_review_tabs(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.session.as_ref()?.upgrade()?;
        if self.history.tabs.is_empty() {
            return None;
        }
        let tabs = self
            .history
            .tabs
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, tab)| {
                let label = tab
                    .path
                    .as_ref()
                    .map(|path| file_name(path).to_owned().into())
                    .unwrap_or_else(|| scope_label(session.read(cx), tab.scope));
                let selected = self.history.selected.as_ref() == Some(&tab);
                let activate = tab.clone();
                h_flex()
                    .id(("review-source-tab", index))
                    .test_support()
                    .h(px(34.))
                    .flex_none()
                    .max_w(px(190.))
                    .gap(px(2.))
                    .when(selected, |row| {
                        row.border_b_2().border_color(color(theme::ACCENT))
                    })
                    .child(
                        Button::new(("select-review-source", index))
                            .small()
                            .ghost()
                            .tab_index(0)
                            .label(label.clone())
                            .max_w(px(160.))
                            .overflow_hidden()
                            .icon(
                                Icon::new(if tab.path.is_some() {
                                    Lucide::File
                                } else if tab.scope.is_some_and(ChangeScope::is_isolated) {
                                    Lucide::GitFork
                                } else {
                                    Lucide::Diff
                                })
                                .size(px(12.)),
                            )
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.select_tab(activate.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new(("close-review-source", index))
                            .xsmall()
                            .ghost()
                            .tab_index(0)
                            .icon(Icon::new(Lucide::X).size(px(11.)))
                            .tooltip(format!("关闭 {label}"))
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.close_tab(&tab, cx);
                                if panel.has_review_tabs() {
                                    panel.focus_panel(window, cx);
                                }
                            })),
                    )
            })
            .collect::<Vec<_>>();
        Some(
            h_flex()
                .id("review-source-tabs")
                .test_support()
                .role(Role::TabList)
                .aria_label("改动标签页")
                .h(px(35.))
                .flex_none()
                .px(px(10.))
                .overflow_x_scroll()
                .track_scroll(&self.history.tab_scroll)
                .border_b_1()
                .border_color(color(theme::LINE_SOFT))
                .children(tabs)
                .into_any_element(),
        )
    }

    pub(super) fn render_history(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tab = self.history.selected.as_ref()?.clone();
        let scope = tab.scope?;
        let session = self.session.as_ref()?.upgrade()?;
        let conversation = session.read(cx);
        let isolated = scope.is_isolated();
        let base_comparison = scope == ChangeScope::Main;
        let read_only = isolated || base_comparison;
        let scope_files = if base_comparison {
            self.history
                .main
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .map_or(&[][..], |changes| changes.files.as_slice())
        } else {
            conversation.review_source(scope).0
        };
        let files: Vec<_> = scope_files
            .iter()
            .filter(|file| {
                tab.path.as_ref().is_none_or(|path| path == &file.path)
                    && !conversation.review_file_reverted(scope, &file.path)
            })
            .cloned()
            .collect();
        let (add, del) = counts(&files);
        let sources = conversation.review_sources();
        #[cfg(target_os = "macos")]
        let sources = if conversation.isolated.as_ref().is_some_and(|run| !run.files().is_empty()) {
            sources.into_iter().chain([(ChangeScope::Isolated, "独立副本".into())]).collect()
        } else { sources };
        let label = scope_label(conversation, Some(scope));
        let label = match &tab.path {
            Some(path) => format!("{label} › {}", file_name(path)).into(),
            None => label,
        };
        let panel = cx.entity().downgrade();
        let chooser = Button::new("review-source-pick")
            .ghost()
            .small()
            .flex_none()
            .max_w(px(220.))
            .accessibility_label(label.clone())
            .child(div().min_w_0().truncate().child(label))
            .child(Icon::new(Lucide::ChevronDown).size(px(13.)))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                let items = [
                    (Some(ChangeScope::Session), "本次会话".into()),
                    (None, "未提交改动".into()),
                    (Some(ChangeScope::Main), "与 main 比较".into()),
                ];
                for (source, label) in items.into_iter().chain(
                    sources
                        .iter()
                        .map(|(scope, label)| (Some(*scope), label.clone())),
                ) {
                    let panel = panel.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(source == Some(scope))
                            .on_click(move |_, _, cx| {
                                panel
                                    .update(cx, |panel, cx| {
                                        panel.select_tab(
                                            Tab {
                                                scope: source,
                                                path: None,
                                            },
                                            cx,
                                        )
                                    })
                                    .ok();
                            }),
                    );
                }
                menu
            });
        let is_open = |index: usize, file: &FileDiff| {
            self.history
                .folds
                .get(&tab)
                .and_then(|map| map.get(&file.path))
                .copied()
                .unwrap_or(index == 0)
        };
        let all_closed = !files
            .iter()
            .enumerate()
            .any(|(index, file)| is_open(index, file));
        let tab_for_folds = tab.clone();
        let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        let can_restore = conversation.can_restore_review(scope);
        let busy = conversation.is_running();
        let mixed_paths = if scope == ChangeScope::Session {
            conversation.mixed_review_paths()
        } else {
            0
        };
        #[cfg(target_os = "macos")]
        let delivery = isolated.then(|| conversation.isolated.as_ref()).flatten().map(|run| IsolatedReview {
            evidence: format!("{} · {}", run.base(), run.command()),
            exported: run.exported(),
            working: run.working(),
            applied: run.applied(),
            output: run.test_output().map(|(output, timed_out)| (output.to_string(), timed_out)),
        });
        #[cfg(target_os = "macos")]
        let failed = delivery.as_ref().and_then(|review| review.output.as_ref().map(|(_, timed_out)| *timed_out));
        #[cfg(not(target_os = "macos"))]
        let failed = None::<bool>;
        let file_path = tab.path.clone();
        let target = session.downgrade();
        let sections = files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let open = is_open(index, file);
                let path = file.path.clone();
                let tab = tab.clone();
                let target = target.clone();
                let revert_path = path.clone();
                let header = h_flex()
                    .h(px(38.))
                    .flex_none()
                    .px(px(10.))
                    .gap(px(4.))
                    .bg(color(theme::REVIEW_FILE))
                    .border_y_1()
                    .border_color(color(theme::LINE_SOFT))
                    .child(
                        Button::new(("review-history-file", index))
                            .ghost()
                            .small()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .accessibility_label(path.clone())
                            .child(
                                Icon::new(if open {
                                    Lucide::ChevronDown
                                } else {
                                    Lucide::ChevronRight
                                })
                                .size(px(12.)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(12.5))
                                    .text_left()
                                    .child(path.clone()),
                            )
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel
                                    .history
                                    .folds
                                    .entry(tab.clone())
                                    .or_default()
                                    .insert(path.clone(), !open);
                                cx.notify();
                            })),
                    )
                    .child(line_counts(file.additions, file.deletions))
                    .when(!read_only, |header| {
                        header.child(
                            Button::new(("review-revert-file", index))
                                .ghost()
                                .xsmall()
                                .disabled(busy)
                                .icon(Icon::new(Lucide::Undo2))
                                .tooltip("撤回文件改动")
                                .on_click(move |_, window, cx| {
                                    confirm_history_revert(
                                        target.clone(),
                                        scope,
                                        Some(revert_path.clone()),
                                        window,
                                        cx,
                                    )
                                }),
                        )
                    });
                v_flex().child(header).when(open, |section| {
                    section.child(self.render_history_diff(scope, file, index, !isolated, cx))
                })
            })
            .collect::<Vec<_>>();
        let target = session.downgrade();
        let restore_target = target.clone();
        let notes_count = self.history.notes.len();
        let empty = if isolated {
            "没有可审查的补丁".into()
        } else if base_comparison {
            match self.history.main.as_ref() {
                None => "正在比较…".into(),
                Some(Err(error)) => format!("无法与 main 比较：{error}"),
                Some(Ok(_)) => "与 main 没有差异".into(),
            }
        } else {
            "没有净改动".into()
        };
        let patch = git::review_patch(files.iter());
        let menu = Button::new("review-history-more")
            .ghost()
            .xsmall()
            .icon(Icon::new(Lucide::Ellipsis))
            .tooltip("更多审查操作")
            .dropdown_menu(move |menu, _, _| {
                let copy = patch.clone();
                let export = patch.clone();
                menu.item(
                    PopupMenuItem::new("复制补丁")
                        .disabled(copy.is_empty())
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                )
                .item(
                    PopupMenuItem::new("导出补丁…")
                        .disabled(export.is_empty())
                        .on_click(move |_, _, cx| {
                            let bytes = export.clone();
                            let chosen = cx.prompt_for_new_path(
                                std::path::Path::new("/"),
                                Some("changes.patch"),
                            );
                            cx.spawn(async move |cx| {
                                if let Ok(Ok(Some(path))) = chosen.await {
                                    let _ = std::fs::write(path, bytes);
                                }
                                let _ = cx;
                            })
                            .detach();
                        }),
                )
            });
        let content = v_flex()
                .id("review-history")
                .test_support()
                .track_focus(&self.focus)
                .size_full()
                .min_h_0()
                .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        cx.emit(ReviewEvent::Close);
                    }
                }))
                .children(self.render_review_tabs(cx))
                .child(
                    h_flex()
                        .h(px(52.))
                        .flex_none()
                        .px(px(10.))
                        .gap(px(4.))
                        .border_b_1()
                        .border_color(color(theme::LINE_SOFT))
                        .child(chooser)
                        .child(line_counts(add, del))
                        .child(div().flex_1())
                        .child(
                            Button::new("wide-history-review")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::Columns2))
                                .tooltip("切换审查面板宽度")
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ReviewEvent::Wide))),
                        )
                        .child(
                            Button::new("history-review-close")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::X))
                                .tooltip("关闭审查")
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ReviewEvent::Close))),
                        ),
                )
                .child(
                    h_flex()
                        .h(px(42.))
                        .flex_none()
                        .px(px(14.))
                        .gap(px(5.))
                        .text_size(px(12.5))
                        .text_color(color(theme::MUTED))
                        .child(format!("{} 个文件", files.len()))
                        .when(isolated && !files.is_empty(), |row| {
                            row.child(match failed {
                                Some(timed_out) => div().text_color(color(theme::RED))
                                    .child(if timed_out { "· 测试超时" } else { "· 测试未通过" }),
                                None => div().text_color(color(theme::GREEN)).child("· 测试通过"),
                            })
                        })
                        .when(mixed_paths > 0, |row| {
                            row.child(format!("· {mixed_paths} 个含轮间改动"))
                        })
                        .child(div().flex_1())
                        .when(can_restore, |row| {
                            row.child(
                                Button::new("restore-history")
                                    .ghost()
                                    .small()
                                    .label("恢复")
                                    .disabled(busy)
                                    .on_click(move |_, _, cx| {
                                        restore_target
                                            .update(cx, |session, cx| {
                                                session.apply_review(scope, None, true, cx)
                                            })
                                            .ok();
                                    }),
                            )
                        })
                        .when(!files.is_empty(), |row| {
                            row.child(
                                Button::new("fold-history")
                                    .ghost()
                                    .small()
                                    .label(if all_closed {
                                        "全部展开"
                                    } else {
                                        "全部折叠"
                                    })
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.history.folds.insert(
                                            tab_for_folds.clone(),
                                            paths
                                                .iter()
                                                .map(|path| (path.clone(), all_closed))
                                                .collect(),
                                        );
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(!isolated, |row| row.child(menu)),
                )
                .children({
                    #[cfg(target_os = "macos")]
                    let evidence = delivery.as_ref().map(|review| {
                        div().px(px(14.)).pb(px(10.)).text_size(px(12.))
                            .font_family(cx.theme().mono_font_family.clone()).text_color(color(theme::MUTED))
                            .child(review.evidence.clone())
                    });
                    #[cfg(not(target_os = "macos"))]
                    let evidence = None::<gpui_kit::Div>;
                    evidence
                })
                .child(
                    v_flex()
                        .id("history-files")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.history.scroll)
                        .when(files.is_empty(), |body| {
                            body.child(div().m_auto().text_color(color(theme::MUTED)).child(empty))
                        })
                        .children({
                            #[cfg(target_os = "macos")]
                            let output = delivery.as_ref().and_then(|review| review.output.clone());
                            #[cfg(not(target_os = "macos"))]
                            let output = None::<(String, bool)>;
                            output.map(|(output, _)| self.render_test_output(&tab, output, cx))
                        })
                        .children(sections),
                )
                .when(notes_count > 0 && !isolated, |root| {
                    root.child(
                        h_flex()
                            .h(px(36.))
                            .flex_none()
                            .px(px(14.))
                            .border_t_1()
                            .border_color(color(theme::LINE_SOFT))
                            .child(format!("{notes_count} 条批注"))
                            .child(div().flex_1())
                            .child(
                                Button::new("send-history-notes")
                                    .ghost()
                                    .small()
                                    .label("合并到输入框")
                                    .on_click(cx.listener(|panel, _, _, cx| {
                                        let notes = std::mem::take(&mut panel.history.notes);
                                        panel.save_notes(cx);
                                        let text = notes
                                            .into_values()
                                            .map(|note| {
                                                format!(
                                                    "{}\n{} · {}\n{}",
                                                    note.text, note.label, note.location, note.code
                                                )
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n\n");
                                        cx.emit(ReviewEvent::Notes(text.into()));
                                        cx.notify();
                                    })),
                            ),
                    )
                })
                .when(!read_only, |root| {
                    root.child(
                        h_flex()
                            .h(px(58.))
                            .flex_none()
                            .px(px(12.))
                            .gap(px(5.))
                            .border_t_1()
                            .border_color(color(theme::LINE_SOFT))
                            .child(
                                Button::new("revert-history")
                                    .ghost()
                                    .small()
                                    .disabled(busy || files.is_empty())
                                    .label(if tab.path.is_some() {
                                        "撤回文件改动"
                                    } else if scope == ChangeScope::Session {
                                        "撤回会话改动"
                                    } else {
                                        "撤回本轮"
                                    })
                                    .on_click(move |_, window, cx| {
                                        confirm_history_revert(
                                            target.clone(),
                                            scope,
                                            file_path.clone(),
                                            window,
                                            cx,
                                        )
                                    }),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("open-other-review")
                                    .outline()
                                    .small()
                                    .label(if scope == ChangeScope::Session {
                                        "未提交改动"
                                    } else {
                                        "查看本次会话"
                                    })
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.select_tab(
                                            Tab {
                                                scope: (scope != ChangeScope::Session)
                                                    .then_some(ChangeScope::Session),
                                                path: None,
                                            },
                                            cx,
                                        )
                                    })),
                            ),
                    )
                })
                ;
        #[cfg(target_os = "macos")]
        let content = content.children(delivery.filter(|_| !files.is_empty()).map(|review| {
            let export_target = session.downgrade();
            let apply_target = session.downgrade();
            let unapply_target = session.downgrade();
            let foot = h_flex().h(px(58.)).flex_none().px(px(12.)).gap(px(5.))
                .border_t_1().border_color(color(theme::LINE_SOFT));
            let status = |text: &'static str| div().flex_1().text_size(px(12.)).text_color(color(theme::MUTED)).child(text);
            if review.output.is_some() {
                return foot.child(status("测试未通过，不能导出或应用"));
            }
            if review.applied {
                return foot.child(status("已应用到项目 · 未提交"))
                    .child(Button::new("unapply-isolated").ghost().small().disabled(review.working)
                        .tab_index(0)
                        .icon(Icon::new(Lucide::Undo2).size(px(14.))).label("撤销应用")
                        .on_click(move |_, window, cx| {
                            let Some(session) = unapply_target.upgrade() else { return; };
                            Workspace::with_global(window, cx, move |workspace, window, cx| {
                                workspace.unapply_isolated(session, window, cx);
                            });
                        }))
                    .child(Button::new("open-worktree-isolated").outline().small()
                        .tab_index(0)
                        .label("查看未提交改动")
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.select_tab(Tab { scope: None, path: None }, cx)
                        })));
            }
            foot.child(status(if review.exported { "补丁已导出" } else { "原工作区未改动" }))
                .child(Button::new("export-isolated").outline().small().disabled(review.working)
                    .tab_index(0)
                    .icon(Icon::new(Lucide::Download).size(px(14.))).label("导出补丁…")
                    .on_click(move |_, window, cx| {
                        let Some(session) = export_target.upgrade() else { return; };
                        Workspace::with_global(window, cx, move |workspace, window, cx| {
                            workspace.export_isolated(session, window, cx);
                        });
                    }))
                .child(Button::new("apply-isolated").primary().small().disabled(review.working)
                    .tab_index(0)
                    .icon(Icon::new(Lucide::Check).size(px(14.))).label("应用到项目…")
                    .on_click(move |_, window, cx| {
                        let Some(session) = apply_target.upgrade() else { return; };
                        Workspace::with_global(window, cx, move |workspace, window, cx| {
                            workspace.apply_isolated(session, window, cx);
                        });
                    }))
        }));
        Some(content.into_any_element())
    }

    fn render_test_output(&self, tab: &Tab, output: String, cx: &mut Context<Self>) -> AnyElement {
        let open = self.history.folds.get(tab).and_then(|folds| folds.get("#output")).copied().unwrap_or(true);
        let tab = tab.clone();
        let header = h_flex().h(px(38.)).flex_none().px(px(10.)).gap(px(4.))
            .bg(color(theme::REVIEW_FILE)).border_y_1().border_color(color(theme::LINE_SOFT))
            .child(Button::new("isolated-test-output-toggle").ghost().small().flex_1().min_w_0()
                .child(Icon::new(if open { Lucide::ChevronDown } else { Lucide::ChevronRight }).size(px(12.)))
                .child(Icon::new(Lucide::SquareTerminal).size(px(13.)))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).text_left().child("测试输出"))
                .child(div().text_size(px(12.)).text_color(color(theme::MUTED)).child("最后 16 KB"))
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.history.folds.entry(tab.clone()).or_default().insert("#output".into(), !open);
                    cx.notify();
                })));
        v_flex().flex_none().child(header).when(open, |section| {
            section.child(div().id("isolated-test-output-body").test_support().max_h(px(280.)).overflow_y_scroll()
                .px(px(18.)).pt(px(10.)).pb(px(12.))
                .font_family(cx.theme().mono_font_family.clone()).text_size(px(12.)).line_height(px(19.))
                .text_color(color(theme::TEXT_2))
                .child(gpui_kit::base::SelectableText::new("isolated-test-output-text", output)))
        }).into_any_element()
    }

    fn render_history_diff(
        &self,
        scope: ChangeScope,
        file: &FileDiff,
        index: usize,
        commentable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        if !commentable {
            let lines = || file.hunks.iter().flat_map(|hunk| &hunk.lines);
            let width = lines().map(|line| {
                line.text.chars().map(|ch| match ch {
                    '\t' => 4,
                    ch if ch.is_ascii() => 1,
                    _ => 2,
                }).sum::<usize>()
            }).max().unwrap_or_default();
            return div().id(("isolated-diff", index)).w_full().min_w_0().overflow_x_scroll()
                .child(v_flex().w_full().min_w(px(110. + width as f32 * 8.))
                    .children(lines().map(|line| diff_row(line, false, mono.clone()))))
                .into_any_element();
        }
        let Some(session) = self.session.as_ref().and_then(WeakEntity::upgrade) else {
            return div().into_any_element();
        };
        let label = scope_label(session.read(cx), Some(scope));
        let mut rows = Vec::new();
        for (hunk_index, hunk) in file.hunks.iter().enumerate() {
            for (line_index, line) in hunk
                .lines
                .iter()
                .enumerate()
                .take(MAX_FILE_LINES.saturating_sub(rows.len()))
            {
                let key = (
                    scope,
                    file.path.clone(),
                    hunk_index,
                    line_index,
                    line.text.clone(),
                );
                let label = label.clone();
                let noted = self.history.notes.contains_key(&key);
                let number = line.new_number.or(line.old_number).unwrap_or_default();
                let at = format!(
                    "{} · {}:{}",
                    file.path,
                    if line.new_number.is_some() {
                        "新"
                    } else {
                        "旧"
                    },
                    number
                );
                let code = line.text.clone();
                rows.push(
                    h_flex()
                        .w_full()
                        .group("review-line")
                        .child(
                            Button::new(format!(
                                "review-comment-{index}-{hunk_index}-{line_index}"
                            ))
                            .ghost()
                            .xsmall()
                            .flex_none()
                            .icon(
                                Icon::new(if noted {
                                    Lucide::MessageSquare
                                } else {
                                    Lucide::Plus
                                })
                                .size(px(12.)),
                            )
                            .when(!noted, |button| {
                                button
                                    .opacity(0.)
                                    .group_hover("review-line", |style| style.opacity(1.))
                                    .focus_visible(|style| style.opacity(1.))
                            })
                            .tooltip(if noted {
                                "编辑批注"
                            } else {
                                "添加批注"
                            })
                            .on_click(cx.listener(
                                move |panel, _, window, cx| {
                                    panel.edit_history_note(
                                        key.clone(),
                                        label.clone(),
                                        at.clone(),
                                        code.clone(),
                                        window,
                                        cx,
                                    )
                                },
                            )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(diff_row(line, false, mono.clone())),
                        ),
                );
            }
        }
        v_flex()
            .children(rows)
            .when(file.binary, |body| {
                body.child(div().p_2().child("二进制文件"))
            })
            .into_any_element()
    }

    fn edit_history_note(
        &self,
        key: NoteKey,
        label: SharedString,
        at: String,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self
            .history
            .notes
            .get(&key)
            .map(|note| note.text.clone())
            .unwrap_or_default();
        let input = cx.new(|cx| TextareaState::new(window, cx).default_value(previous));
        let content = input.clone();
        let panel = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let (content, panel, key, label, at, code) = (
                content.clone(),
                panel.clone(),
                key.clone(),
                label.clone(),
                at.clone(),
                code.clone(),
            );
            dialog
                .title("行内批注")
                .child(
                    v_flex()
                        .gap_2()
                        .child(at.clone())
                        .child(code.clone())
                        .child(Textarea::new(&content)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-review-note")
                                .ghost()
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("save-review-note")
                                .primary()
                                .label("保存批注")
                                .on_click(move |_, window, cx| {
                                    let text = content.read(cx).value().trim().to_owned();
                                    panel
                                        .update(cx, |panel, cx| {
                                            if text.is_empty() {
                                                panel.history.notes.remove(&key);
                                            } else {
                                                panel.history.notes.insert(
                                                    key.clone(),
                                                    Note {
                                                        label: label.to_string(),
                                                        location: at.clone(),
                                                        code: code.clone(),
                                                        text,
                                                    },
                                                );
                                            }
                                            panel.save_notes(cx);
                                            cx.notify();
                                        })
                                        .ok();
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
        input.focus_handle(cx).focus(window, cx);
    }
}

pub(crate) fn confirm_history_revert(
    target: WeakEntity<Session>,
    scope: ChangeScope,
    path: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let focus = cx.focus_handle();
    let container = focus.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let (target, path) = (target.clone(), path.clone());
        dialog
            .title(if path.is_some() {
                "撤回文件改动？"
            } else if scope == ChangeScope::Session {
                "撤回会话改动？"
            } else {
                "撤回本轮改动？"
            })
            .on_ok(|_, _, _| false)
            .child(
                div()
                    .id("review-revert-body")
                    .track_focus(&container)
                    .child(
                        "Peregrine 会核对文件的当前版本。已暂存、已提交或后来修改过的内容会保留。",
                    ),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("cancel-review-revert")
                            .ghost()
                            .label("取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm-review-revert")
                            .danger()
                            .label("确认撤回")
                            .on_click(move |_, window, cx| {
                                target
                                    .update(cx, |session, cx| {
                                        session.apply_review(scope, path.as_deref(), false, cx)
                                    })
                                    .ok();
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
    focus.focus(window, cx);
}

pub(crate) fn render_turn_changes(
    session: &Entity<Session>,
    row: usize,
    cx: &App,
) -> Option<AnyElement> {
    if !crate::workspace::changes_on() {
        return None;
    }
    let conversation = session.read(cx);
    let sent_at = conversation.change_turn_at(row)?;
    let scope = ChangeScope::Turn(sent_at);
    let (all, reverted) = conversation.review_source(scope);
    if all.is_empty() {
        return None;
    }
    let files = all
        .iter()
        .filter(|file| !conversation.review_file_reverted(scope, &file.path))
        .collect::<Vec<_>>();
    let shown = if conversation.review_changes.more.contains(&sent_at) {
        files.len()
    } else {
        INLINE_FILES
    };
    let (add, del) = files.iter().fold((0, 0), |(add, del), file| {
        (add + file.additions, del + file.deletions)
    });
    let source = session.downgrade();
    let review_source = source.clone();
    let undo = conversation.can_restore_review(scope);
    let busy = conversation.is_running();
    let header = h_flex()
        .h(px(45.))
        .min_w_0()
        .px(px(10.))
        .gap(px(7.))
        .text_size(px(13.))
        .child(
            div()
                .size(px(22.))
                .flex_none()
                .rounded(px(7.))
                .flex()
                .items_center()
                .justify_center()
                .bg(if files.is_empty() {
                    color(theme::HOVER).into()
                } else {
                    linear_gradient(
                        150.,
                        linear_color_stop(color(theme::Tone::new(0x62cf95, 0x4fc084)), 0.),
                        linear_color_stop(color(theme::Tone::new(0x2b9560, 0x23945c)), 1.),
                    )
                })
                .child(
                    Icon::new(if files.is_empty() {
                        Lucide::Undo2
                    } else {
                        Lucide::SquarePen
                    })
                    .size(px(11.))
                    .text_color(if files.is_empty() {
                        color(theme::MUTED)
                    } else {
                        gpui_kit::white()
                    }),
                ),
        )
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(if files.is_empty() {
                    "本轮改动已撤回".into()
                } else {
                    format!("修改了 {} 个文件", files.len())
                }),
        )
        .child(turn_totals(add, del))
        .child(div().flex_1())
        .when(reverted > 0 && !files.is_empty(), |row| {
            row.child(
                div()
                    .text_size(px(11.))
                    .text_color(color(theme::MUTED))
                    .child("部分撤回"),
            )
        })
        .when(undo || !files.is_empty(), |row| {
            row.child(
                Button::new("turn-undo")
                    .ghost()
                    .xsmall()
                    .disabled(busy)
                    .label(if undo { "恢复" } else { "撤回" })
                    .on_click(move |_, window, cx| {
                        if undo {
                            source
                                .update(cx, |session, cx| {
                                    session.apply_review(scope, None, true, cx)
                                })
                                .ok();
                        } else {
                            confirm_history_revert(source.clone(), scope, None, window, cx);
                        }
                    }),
            )
        })
        .when(!files.is_empty(), |row| {
            row.child(
                Button::new("turn-review")
                    .ghost()
                    .xsmall()
                    .label("审查")
                    .text_color(color(theme::ACCENT_TEXT))
                    .on_click(move |_, window, cx| {
                        let source = review_source.clone();
                        Workspace::with_global(window, cx, move |workspace, window, cx| {
                            workspace.open_history_review(source, scope, None, window, cx)
                        });
                    }),
            )
        });
    let code_font = cx.theme().mono_font_family.clone();
    let rows = files
        .iter()
        .take(shown)
        .enumerate()
        .map(|(index, file)| {
            let long = file.additions + file.deletions > INLINE_LINES || file.binary;
            let path = file.path.clone();
            let open = conversation
                .review_changes
                .inline
                .get(&(sent_at, path.clone()))
                .is_some_and(|(open, _)| *open);
            let source = session.downgrade();
            let label = if long {
                format!("{}，在右侧查看", file.path)
            } else {
                file.path.clone()
            };
            let folder = file
                .path
                .rsplit_once('/')
                .map(|(folder, _)| format!("{folder}/"));
            let button = Button::new(("turn-file", index))
                .ghost()
                .h(px(36.))
                .w_full()
                .rounded(px(0.))
                .px(px(14.))
                .border_t_1()
                .border_color(color(theme::LINE_SOFT))
                .justify_start()
                .text_size(px(12.))
                .accessibility_label(label.clone())
                .tooltip(label)
                .child(
                    Icon::new(if long {
                        Lucide::PanelRight
                    } else if open {
                        Lucide::ChevronDown
                    } else {
                        Lucide::ChevronRight
                    })
                    .size(px(11.)),
                )
                .child(Icon::new(Lucide::File).size(px(13.)))
                .child(
                    div()
                        .truncate()
                        .font_family(code_font.clone())
                        .child(file_name(&file.path).to_owned()),
                )
                .when_some(folder, |button, folder| {
                    button.child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(color(theme::FAINT))
                            .font_family(code_font.clone())
                            .child(folder),
                    )
                })
                .child(div().flex_1())
                .child(line_counts(file.additions, file.deletions))
                .on_click(move |_, window, cx| {
                    let (source, path) = (source.clone(), path.clone());
                    if long {
                        Workspace::with_global(window, cx, move |workspace, window, cx| {
                            workspace.open_history_review(source, scope, Some(path), window, cx)
                        });
                    } else {
                        source
                            .update(cx, |session, cx| {
                                session.toggle_inline_review(sent_at, Some(path), cx)
                            })
                            .ok();
                    }
                });
            v_flex().child(button).when(open && !long, |row| {
                row.child(
                    v_flex().py(px(4.)).bg(color(theme::PANEL)).children(
                        file.hunks
                            .iter()
                            .flat_map(|hunk| &hunk.lines)
                            .map(|line| diff_row(line, false, code_font.clone())),
                    ),
                )
            })
        })
        .collect::<Vec<_>>();
    let source = session.downgrade();
    let extra = files.len().saturating_sub(INLINE_FILES);
    let more_label = if shown == INLINE_FILES {
        format!("展开更多 {extra} 个文件")
    } else {
        format!("收起其余 {extra} 个文件")
    };
    Some(
        v_flex()
            .id(("turn-changes", sent_at))
            .test_support()
            .min_w_0()
            .mt(px(10.))
            .rounded(px(12.))
            .overflow_hidden()
            .border_1()
            .border_color(color(theme::LINE))
            .bg(theme::alpha(
                theme::GREEN,
                if files.is_empty() { 0. } else { 0.045 },
            ))
            .hover(|style| style.border_color(color(theme::MUTED)))
            .child(header)
            .children(rows)
            .when(extra > 0, |card| {
                card.child(
                    Button::new("more-turn-files")
                        .ghost()
                        .justify_start()
                        .w_full()
                        .h(px(32.))
                        .px(px(16.))
                        .border_t_1()
                        .border_color(color(theme::LINE_SOFT))
                        .text_size(px(12.))
                        .accessibility_label(more_label.clone())
                        .child(
                            Icon::new(if shown == INLINE_FILES {
                                Lucide::ChevronRight
                            } else {
                                Lucide::ChevronUp
                            })
                            .size(px(11.)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_left()
                                .text_color(color(theme::MUTED))
                                .child(more_label),
                        )
                        .on_click(move |_, _, cx| {
                            source
                                .update(cx, |session, cx| {
                                    session.toggle_inline_review(sent_at, None, cx)
                                })
                                .ok();
                        }),
                )
            })
            .into_any_element(),
    )
}

fn turn_totals(add: usize, del: usize) -> impl IntoElement {
    let pill = |count, tone, prefix| {
        div()
            .px(px(7.))
            .py(px(2.))
            .rounded_full()
            .border_1()
            .border_color(theme::alpha(tone, 0.22))
            .bg(theme::alpha(tone, 0.09))
            .text_color(color(tone))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(format!("{prefix}{count}"))
    };
    h_flex()
        .flex_none()
        .gap(px(4.))
        .when(add > 0, |row| row.child(pill(add, theme::GREEN, "+")))
        .when(del > 0, |row| row.child(pill(del, theme::RED, "−")))
}
