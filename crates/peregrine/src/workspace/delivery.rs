//! Review, export and undo for previously saved isolated-edit results.
//! New Worktree conversations use the normal session and Git review paths.
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use agent_orchestration::isolated_edit::{Applied, FailedCheck, PatchExport, ReviewedPatch};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogEntrance, DialogFooter};
use gpui_kit::component::notification::Notification;

use super::*;
use crate::git::{self, FileDiff};
use crate::session::ChangeScope;

mod journal;

pub(crate) struct Run {
    id: uuid::Uuid,
    anchor: usize,
    task: String,
    revision: String,
    command: String,
    members: Vec<Member>,
    status: RunStatus,
}

pub(crate) struct Member {
    files: Vec<String>,
    task: String,
    state: MemberState,
}

#[derive(Clone)]
enum MemberState {
    Done,
    Cancelled,
    Failed(SharedString),
}

enum RunStatus {
    Blocked,
    Failed(SharedString),
    /// The combined change ran, but its tests did not pass.
    Rejected {
        check: FailedCheck,
        files: Vec<FileDiff>,
    },
    Ready {
        patch: ReviewedPatch,
        files: Vec<FileDiff>,
        exported: Option<PathBuf>,
        applied: Option<Applied>,
        /// Exporting, applying or undoing is in progress.
        busy: bool,
    },
}

impl Member {
    fn label(&self) -> String {
        label(&self.files)
    }
}

fn label(files: &[String]) -> String {
    match files {
        [] => "源文件".into(),
        [one] => one.clone(),
        [first, second] => format!("{first}、{second}"),
        [first, rest @ ..] => format!("{first} 等 {} 个文件", rest.len() + 1),
    }
}

/// Prose with inline monospace runs that wraps as one paragraph.
fn tinted_sentence(
    parts: &[(&str, bool)],
    mono: SharedString,
    tone: theme::Tone,
    window: &Window,
) -> AnyElement {
    let style = window.text_style();
    let mut text = String::new();
    let mut runs = Vec::new();
    for (content, is_mono) in parts {
        let font = if *is_mono {
            gpui_kit::Font {
                family: mono.clone(),
                ..style.font()
            }
        } else {
            style.font()
        };
        text.push_str(content);
        runs.push(gpui_kit::TextRun {
            len: content.len(),
            font,
            color: color(tone),
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    div()
        .child(gpui_kit::StyledText::new(text).with_runs(runs))
        .into_any_element()
}

impl Run {
    fn status_label(&self) -> &'static str {
        let parallel = self.parallel();
        match &self.status {
            RunStatus::Blocked => "未交付",
            RunStatus::Failed(_) if parallel => "未交付",
            RunStatus::Failed(_) => "未完成",
            RunStatus::Rejected { .. } => "测试未通过",
            RunStatus::Ready {
                applied: Some(_), ..
            } => "已应用到项目",
            RunStatus::Ready { exported, .. } if exported.is_some() => "补丁已导出",
            RunStatus::Ready { .. } => "待审查",
        }
    }

    pub(crate) fn clamp_anchor(&mut self, rows: usize) {
        self.anchor = self.anchor.min(rows);
    }

    pub(super) fn busy(&self) -> bool {
        self.working()
    }

    fn parallel(&self) -> bool {
        self.members.len() > 1
    }

    pub(crate) fn files(&self) -> &[FileDiff] {
        match &self.status {
            RunStatus::Ready { files, .. } | RunStatus::Rejected { files, .. } => files,
            _ => &[],
        }
    }

    /// The tests passed, so the change can be exported or applied.
    pub(crate) fn deliverable(&self) -> bool {
        matches!(self.status, RunStatus::Ready { .. })
    }

    pub(crate) fn applied(&self) -> bool {
        matches!(
            self.status,
            RunStatus::Ready {
                applied: Some(_),
                ..
            }
        )
    }

    /// The end of the failed test output, and whether the run hit its time limit.
    pub(crate) fn test_output(&self) -> Option<(&str, bool)> {
        match &self.status {
            RunStatus::Rejected { check, .. } => Some((check.output(), check.timed_out())),
            _ => None,
        }
    }

    pub(crate) fn base(&self) -> &str {
        self.revision.get(..7).unwrap_or("—")
    }

    /// The test command this run uses; after the check, the one that passed.
    pub(crate) fn command(&self) -> &str {
        match &self.status {
            RunStatus::Ready { patch, .. } => patch.command(),
            RunStatus::Rejected { check, .. } => check.command(),
            _ => &self.command,
        }
    }

    pub(crate) fn exported(&self) -> bool {
        matches!(
            &self.status,
            RunStatus::Ready {
                exported: Some(_),
                ..
            }
        )
    }

    /// Exporting, applying or undoing is in progress.
    pub(crate) fn working(&self) -> bool {
        matches!(self.status, RunStatus::Ready { busy: true, .. })
    }
}

impl RunStatus {
    fn ready(
        patch: ReviewedPatch,
        exported: Option<PathBuf>,
        applied: Option<Applied>,
    ) -> Result<Self, agent_orchestration::Error> {
        Ok(Self::Ready {
            files: changed_files(patch.diff(), patch.changed_paths())?,
            patch,
            exported,
            applied,
            busy: false,
        })
    }

    fn rejected(check: FailedCheck) -> Result<Self, agent_orchestration::Error> {
        Ok(Self::Rejected {
            files: changed_files(check.diff(), check.changed_paths())?,
            check,
        })
    }
}

fn changed_files(
    diff: &str,
    paths: &[String],
) -> Result<Vec<FileDiff>, agent_orchestration::Error> {
    let mut files = git::parse_diff(diff);
    if files.len() != paths.len() {
        return Err(agent_orchestration::Error::Conflict);
    }
    for (file, path) in files.iter_mut().zip(paths) {
        file.path.clone_from(path);
    }
    Ok(files)
}

fn failure(error: agent_orchestration::Error) -> SharedString {
    match error {
        agent_orchestration::Error::Conflict => "文件或补丁发生变化，无法完成核对。".into(),
        agent_orchestration::Error::Io(error) => format!("文件操作失败（{error}）").into(),
        error => format!("补丁操作失败（{error}）").into(),
    }
}

impl Workspace {
    pub(crate) fn export_isolated(
        &mut self,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = session.read(cx);
        let Some(run) = &state.isolated else {
            return;
        };
        if run.busy() || !run.deliverable() || run.applied() {
            return;
        }
        let id = run.id;
        let home = dirs::download_dir()
            .filter(|dir| dir.is_dir())
            .or_else(|| dirs::home_dir())
            .unwrap_or_else(|| PathBuf::from("/"));
        let name = format!("isolated-{}.patch", run.base());
        let choice = cx.prompt_for_new_path(&home, Some(&name));
        cx.spawn_in(window, async move |workspace, cx| match choice.await {
            Ok(Ok(Some(path))) => {
                let _ = workspace.update_in(cx, |this, window, cx| {
                    this.confirm_isolated_destination(session, id, &path, window, cx);
                });
            }
            Ok(Err(error)) => {
                let _ = workspace.update_in(cx, |_, window, cx| {
                    window.push_notification(format!("无法选择补丁位置（{error}）"), cx)
                });
            }
            _ => {}
        })
        .detach();
    }

    fn confirm_isolated_destination(
        &mut self,
        session: Entity<Session>,
        id: uuid::Uuid,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focused_session(cx).as_ref() != Some(&session) {
            return;
        }
        let Some(run) = session
            .read(cx)
            .isolated
            .as_ref()
            .filter(|run| run.id == id && !run.busy() && !run.applied())
        else {
            return;
        };
        let RunStatus::Ready { patch, files, .. } = &run.status else {
            return;
        };
        let permit = match patch.prepare_export(path) {
            Ok(permit) => permit,
            Err(agent_orchestration::Error::Conflict) => {
                window.push_notification("同名补丁已存在，请选择新的保存位置。", cx);
                return;
            }
            Err(error) => {
                window.push_notification(failure(error), cx);
                return;
            }
        };
        let base = format!("独立副本 · {} · {} 个文件", run.base(), files.len());
        let location = format!(
            "测试通过。导出当前审查的差异到 {}，可在对应基线上应用。",
            permit.destination().display()
        );
        let permit = Rc::new(RefCell::new(Some(permit)));
        let focus = cx.focus_handle();
        let container = focus.clone();
        let workspace = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, _| {
            let (permit, workspace, session) = (permit.clone(), workspace.clone(), session.clone());
            dialog
                .centered()
                .width(px(480.).min(window.viewport_size().width - px(32.)))
                .entrance(DialogEntrance::Fade)
                .close_button(false)
                .title(
                    h_flex()
                        .gap(px(8.))
                        .child(Icon::new(Lucide::Download).size(px(16.)))
                        .child("确认导出补丁？"),
                )
                .on_ok(|_, _, _| false)
                .child(
                    v_flex()
                        .id("isolated-export-dialog")
                        .test_support()
                        .track_focus(&container)
                        .gap(px(8.))
                        .text_size(px(13.))
                        .text_color(color(theme::MUTED))
                        .child(base.clone())
                        .child(location.clone()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-isolated-export")
                                .ghost()
                                .tab_index(0)
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-isolated-export")
                                .primary()
                                .tab_index(0)
                                .label("确认导出")
                                .on_click(move |_, window, cx| {
                                    let Some(permit) = permit.borrow_mut().take() else {
                                        return;
                                    };
                                    let _ = workspace.update(cx, |workspace, cx| {
                                        workspace.publish_isolated(
                                            session.clone(),
                                            id,
                                            permit,
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
        window.defer(cx, move |window, cx| focus.focus(window, cx));
    }

    fn publish_isolated(
        &mut self,
        session: Entity<Session>,
        id: uuid::Uuid,
        permit: PatchExport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let started = session.update(cx, |state, cx| {
            let Some(run) = state
                .isolated
                .as_mut()
                .filter(|run| run.id == id && !run.busy())
            else {
                return false;
            };
            let RunStatus::Ready {
                patch,
                busy,
                applied: None,
                ..
            } = &mut run.status
            else {
                return false;
            };
            if patch.fingerprint() != permit.patch().fingerprint() {
                return false;
            }
            *busy = true;
            cx.notify();
            true
        });
        window.close_dialog(cx);
        if !started {
            return;
        }
        cx.spawn_in(window, async move |workspace, cx| {
            let result = cx.background_spawn(async move { permit.confirm() }).await;
            let _ = workspace.update_in(cx, |workspace, window, cx| {
                session.update(cx, |state, cx| {
                    let conversation = state.conversation_id();
                    let Some(run) = state.isolated.as_mut().filter(|run| run.id == id) else {
                        return;
                    };
                    let RunStatus::Ready { busy, exported, .. } = &mut run.status else {
                        return;
                    };
                    *busy = false;
                    match result {
                        Ok(path) => {
                            window.push_notification(format!("已导出补丁 {}", path.display()), cx);
                            *exported = Some(path);
                            if let Some(chat) = conversation
                                && let Err(error) = run.save(chat)
                            {
                                window.push_notification(
                                    format!("补丁已导出，无法保存导出记录：{error}"),
                                    cx,
                                );
                            }
                        }
                        Err(error) => window.push_notification(failure(error), cx),
                    }
                    refresh_card(state, cx);
                    cx.emit(crate::session::SessionEvent::Updated);
                });
                workspace.review.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        })
        .detach();
    }

    /// Checks the project for local edits to the changed files, then asks before applying.
    pub(crate) fn apply_isolated(
        &mut self,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = session.read(cx);
        let Some(run) = state.isolated.as_ref().filter(|run| !run.busy()) else {
            return;
        };
        let RunStatus::Ready {
            patch,
            applied: None,
            ..
        } = &run.status
        else {
            return;
        };
        let (id, patch, project) = (run.id, patch.clone(), state.project().to_path_buf());
        cx.spawn_in(window, async move |workspace, cx| {
            let checked = cx
                .background_spawn(async move {
                    let conflicts = patch.apply_conflicts(&project)?;
                    Ok::<_, agent_orchestration::Error>((conflicts, git::branch(&project)))
                })
                .await;
            let _ = workspace.update_in(cx, |this, window, cx| match checked {
                Ok((conflicts, branch)) => {
                    this.confirm_apply(session, id, conflicts, branch, window, cx)
                }
                Err(error) => window.push_notification(failure(error), cx),
            });
        })
        .detach();
    }

    fn confirm_apply(
        &mut self,
        session: Entity<Session>,
        id: uuid::Uuid,
        conflicts: Vec<String>,
        branch: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focused_session(cx).as_ref() != Some(&session) {
            return;
        }
        let state = session.read(cx);
        let Some(run) = state
            .isolated
            .as_ref()
            .filter(|run| run.id == id && !run.busy() && run.deliverable() && !run.applied())
        else {
            return;
        };
        let project = store::project_name(state.project());
        let mut heading = project.to_string();
        if let Some(branch) = branch {
            heading.push_str(&format!(" · {branch} 分支"));
        }
        heading.push_str(" · 基线 ");
        let base = run.base().to_owned();
        let files: Vec<(String, usize, usize)> = run
            .files()
            .iter()
            .map(|file| (file.path.clone(), file.additions, file.deletions))
            .collect();
        let blocked = (!conflicts.is_empty()).then(|| label(&conflicts));
        let focus = cx.focus_handle();
        let container = focus.clone();
        let workspace = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let mono = cx.theme().mono_font_family.clone();
            let list = v_flex()
                .id("isolated-apply-files")
                .test_support()
                .mt(px(4.))
                .px(px(12.))
                .py(px(2.))
                .border_1()
                .border_color(color(theme::LINE))
                .rounded(px(10.))
                .text_color(color(theme::TEXT))
                .children(files.iter().enumerate().map(|(index, (path, add, del))| {
                    h_flex()
                        .min_h(px(34.))
                        .min_w_0()
                        .gap(px(10.))
                        .when(index > 0, |row| {
                            row.border_t_1().border_color(color(theme::LINE_SOFT))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .child(path.clone()),
                        )
                        .child(crate::review::line_counts(*add, *del))
                }));
            let verdict = match &blocked {
                Some(name) => h_flex()
                    .id("isolated-apply-conflict")
                    .test_support()
                    .mt(px(6.))
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(10.))
                    .bg(alpha(theme::ACCENT, 0.08))
                    .border_1()
                    .border_color(alpha(theme::ACCENT, 0.22))
                    .text_color(color(theme::ACCENT_TEXT))
                    .child(Icon::new(Lucide::TriangleAlert).size(px(14.)).flex_none())
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(tinted_sentence(
                                &[
                                    (name, true),
                                    (
                                        " 在本地有未提交的改动，和这次补丁冲突，不能直接应用。",
                                        false,
                                    ),
                                ],
                                mono.clone(),
                                theme::ACCENT_TEXT,
                                window,
                            ))
                            .child("先提交或撤回本地改动后再试，或导出补丁手动处理。"),
                    )
                    .into_any_element(),
                None => h_flex()
                    .id("isolated-apply-clean")
                    .test_support()
                    .mt(px(4.))
                    .gap(px(6.))
                    .child(Icon::new(Lucide::CircleCheck).size(px(14.)).flex_none())
                    .child("这些文件在本地没有未提交的改动，可以直接应用。")
                    .into_any_element(),
            };
            let footer = DialogFooter::new().child(
                Button::new("cancel-isolated-apply")
                    .ghost()
                    .tab_index(0)
                    .label("取消")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            );
            let (workspace, session) = (workspace.clone(), session.clone());
            let footer = if blocked.is_some() {
                footer.child(
                    Button::new("isolated-apply-export")
                        .outline()
                        .tab_index(0)
                        .icon(Icon::new(Lucide::Download).size(px(14.)))
                        .label("导出补丁…")
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let session = session.clone();
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.export_isolated(session, window, cx);
                            });
                        }),
                )
            } else {
                footer.child(
                    Button::new("confirm-isolated-apply")
                        .primary()
                        .tab_index(0)
                        .label("应用")
                        .on_click(move |_, window, cx| {
                            let session = session.clone();
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.publish_apply(session, id, window, cx);
                            });
                        }),
                )
            };
            dialog
                .centered()
                .width(px(480.).min(window.viewport_size().width - px(32.)))
                .entrance(DialogEntrance::Fade)
                .close_button(false)
                .title(
                    h_flex()
                        .gap(px(8.))
                        .child(Icon::new(Lucide::Check).size(px(16.)))
                        .child("应用到项目？"),
                )
                .on_ok(|_, _, _| false)
                .child(
                    v_flex()
                        .id("isolated-apply-dialog")
                        .test_support()
                        .track_focus(&container)
                        .gap(px(8.))
                        .text_size(px(13.))
                        .text_color(color(theme::MUTED))
                        .child(
                            h_flex()
                                .flex_wrap()
                                .child(heading.clone())
                                .child(div().font_family(mono.clone()).child(base.clone())),
                        )
                        .child(format!(
                            "把这 {} 个文件的改动写进项目。不会自动提交，应用后可以在审查里查看或撤销。",
                            files.len()
                        ))
                        .child(list)
                        .child(verdict),
                )
                .footer(footer)
        });
        window.defer(cx, move |window, cx| focus.focus(window, cx));
    }

    fn publish_apply(
        &mut self,
        session: Entity<Session>,
        id: uuid::Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        let started = session.update(cx, |state, cx| {
            let project = state.project().to_path_buf();
            let run = state
                .isolated
                .as_mut()
                .filter(|run| run.id == id && !run.busy())?;
            let RunStatus::Ready {
                patch,
                busy,
                applied: None,
                ..
            } = &mut run.status
            else {
                return None;
            };
            *busy = true;
            let started = (patch.clone(), project);
            refresh_card(state, cx);
            Some(started)
        });
        let Some((patch, project)) = started else {
            return;
        };
        let count = patch.changed_paths().len();
        let name = store::project_name(&project).to_string();
        cx.spawn_in(window, async move |workspace, cx| {
            let result = cx
                .background_spawn(async move { patch.apply(&project) })
                .await;
            let _ = workspace.update_in(cx, |workspace, window, cx| {
                let message = match &result {
                    Ok(_) => format!("已把 {count} 个文件应用到 {name}，未提交"),
                    Err(agent_orchestration::Error::Conflict) => {
                        "项目里的这些文件刚刚有了改动，没有应用。".into()
                    }
                    Err(_) => String::new(),
                };
                session.update(cx, |state, cx| {
                    let conversation = state.conversation_id();
                    let Some(run) = state.isolated.as_mut().filter(|run| run.id == id) else {
                        return;
                    };
                    let RunStatus::Ready { busy, applied, .. } = &mut run.status else {
                        return;
                    };
                    *busy = false;
                    if let Ok(done) = &result {
                        *applied = Some(done.clone());
                        if let Some(chat) = conversation
                            && let Err(error) = run.save(chat)
                        {
                            window.push_notification(
                                format!("改动已应用，无法保存应用记录：{error}"),
                                cx,
                            );
                        }
                    }
                    refresh_card(state, cx);
                    cx.emit(crate::session::SessionEvent::Updated);
                });
                match result {
                    Err(error) if message.is_empty() => {
                        window.push_notification(failure(error), cx)
                    }
                    _ => window.push_notification(message, cx),
                }
                workspace.review.update(cx, |review, cx| review.refresh(cx));
                cx.notify();
            });
        })
        .detach();
    }

    /// Reverses the apply when the files still hold exactly what it wrote.
    pub(crate) fn unapply_isolated(
        &mut self,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let started = session.update(cx, |state, cx| {
            let project = state.project().to_path_buf();
            let run = state.isolated.as_mut().filter(|run| !run.busy())?;
            let id = run.id;
            let RunStatus::Ready {
                patch,
                busy,
                applied: Some(applied),
                ..
            } = &mut run.status
            else {
                return None;
            };
            *busy = true;
            let started = (id, patch.clone(), applied.clone(), project);
            refresh_card(state, cx);
            Some(started)
        });
        let Some((id, patch, applied, project)) = started else {
            return;
        };
        cx.spawn_in(window, async move |workspace, cx| {
            let result = cx
                .background_spawn(async move { patch.unapply(&project, &applied) })
                .await;
            let _ = workspace.update_in(cx, |workspace, window, cx| {
                session.update(cx, |state, cx| {
                    let conversation = state.conversation_id();
                    let Some(run) = state.isolated.as_mut().filter(|run| run.id == id) else {
                        return;
                    };
                    let RunStatus::Ready { busy, applied, .. } = &mut run.status else {
                        return;
                    };
                    *busy = false;
                    if result.is_ok() {
                        *applied = None;
                        if let Some(chat) = conversation
                            && let Err(error) = run.save(chat)
                        {
                            window.push_notification(
                                format!("已撤销应用，无法保存记录：{error}"),
                                cx,
                            );
                        }
                    }
                    refresh_card(state, cx);
                    cx.emit(crate::session::SessionEvent::Updated);
                });
                match result {
                    Ok(()) => window.push_notification(
                        Notification::new()
                            .message("已撤销应用，项目恢复到应用前")
                            .icon(Icon::new(Lucide::Undo2)),
                        cx,
                    ),
                    Err(agent_orchestration::Error::Conflict) => window.push_notification(
                        "应用后这些文件又被修改过，不能自动撤销。可以在未提交改动里手动撤回。",
                        cx,
                    ),
                    Err(error) => window.push_notification(failure(error), cx),
                }
                workspace.review.update(cx, |review, cx| review.refresh(cx));
                cx.notify();
            });
        })
        .detach();
    }
}

fn refresh_card(session: &Session, cx: &mut Context<Session>) {
    if let Some(index) = session
        .isolated
        .as_ref()
        .map(|run| run.anchor)
        .filter(|_| !session.items.is_empty())
    {
        let row = index.saturating_sub(1).min(session.items.len() - 1);
        session
            .scroller
            .update(cx, |scroll, cx| scroll.remeasure_items(row..row + 1, cx));
    }
    cx.notify();
}

fn pill(text: impl Into<SharedString>) -> gpui_kit::Div {
    div()
        .flex_none()
        .px(px(7.))
        .py(px(3.))
        .rounded_full()
        .bg(color(theme::HOVER))
        .text_size(px(11.))
        .text_color(color(theme::MUTED))
        .whitespace_nowrap()
        .child(text.into())
}

pub(crate) fn card(
    session: &Entity<Session>,
    row: usize,
    before: bool,
    cx: &App,
) -> Option<AnyElement> {
    let state = session.read(cx);
    let run = state.isolated.as_ref()?;
    let visible = if state.items.is_empty() || run.anchor == 0 {
        row == 0 && before
    } else {
        !before && row + 1 == run.anchor
    };
    if !visible {
        return None;
    }
    let target = session.downgrade();
    let mono = cx.theme().mono_font_family.clone();
    let ready = run.deliverable();
    let rejected = run.test_output();
    let parallel = run.parallel();
    let status = run.status_label();
    let header = h_flex()
        .h(px(42.))
        .gap(px(8.))
        .px(px(14.))
        .border_b_1()
        .border_color(color(theme::LINE_SOFT))
        .child(
            Icon::new(Lucide::GitFork)
                .size(px(14.))
                .text_color(color(theme::MUTED)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(if parallel {
                    format!("独立副本 · {} 位 Pi", run.members.len())
                } else {
                    "独立副本 · Pi".into()
                }),
        )
        .child(pill(status));
    let body = if parallel {
        let check = match &run.status {
            RunStatus::Ready { .. } => div().text_color(color(theme::GREEN)).child("组合测试通过"),
            RunStatus::Rejected { check, .. } => {
                div()
                    .text_color(color(theme::RED))
                    .child(if check.timed_out() {
                        "组合测试超时"
                    } else {
                        "组合测试未通过"
                    })
            }
            RunStatus::Failed(_) => div().text_color(color(theme::RED)).child("未通过"),
            _ => pill("等待组合测试"),
        };
        let notes: Vec<SharedString> = match &run.status {
            RunStatus::Blocked => run
                .members
                .iter()
                .enumerate()
                .filter_map(|(index, member)| match &member.state {
                    MemberState::Failed(error) => Some(format!("Pi {}：{error}", index + 1).into()),
                    _ => None,
                })
                .chain(std::iter::once(
                    "两位成员的改动齐备后才能组合和导出。".into(),
                ))
                .collect(),
            RunStatus::Failed(error) => vec![error.clone()],
            _ => Vec::new(),
        };
        v_flex()
            .px(px(14.))
            .py(px(8.))
            .children(run.members.iter().enumerate().map(|(index, member)| {
                h_flex()
                    .id(("isolated-member", index))
                    .test_support()
                    .min_h(px(38.))
                    .gap(px(9.))
                    .child(
                        Icon::new(Lucide::File)
                            .size(px(14.))
                            .text_color(color(theme::MUTED)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("Pi {}", index + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .child(member.label()),
                    )
                    .child(pill(match member.state {
                        MemberState::Done => "修改已完成",
                        MemberState::Cancelled => "已取消",
                        MemberState::Failed(_) => "未完成",
                    }))
            }))
            .child(
                h_flex()
                    .mt(px(6.))
                    .min_h(px(26.))
                    .gap(px(9.))
                    .text_color(color(theme::MUTED))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .child(run.command().to_owned()),
                    )
                    .child(check),
            )
            .children(notes.into_iter().map(|note| div().pt(px(6.)).child(note)))
    } else {
        let message: SharedString = match &run.status {
            RunStatus::Failed(error) => error.clone(),
            RunStatus::Blocked => "已取消。".into(),
            RunStatus::Ready { files, .. } => format!("Pi 已修改 {} 个文件。", files.len()).into(),
            RunStatus::Rejected { files, check } => format!(
                "Pi 修改了 {} 个文件，测试{}。",
                files.len(),
                if check.timed_out() {
                    "运行超时"
                } else {
                    "没有通过"
                }
            )
            .into(),
        };
        v_flex()
            .px(px(14.))
            .py(px(10.))
            .gap(px(7.))
            .child(message)
            .child(
                h_flex()
                    .gap(px(7.))
                    .text_color(color(theme::MUTED))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .child(run.command().to_owned()),
                    )
                    .when(ready, |row| {
                        row.child(div().text_color(color(theme::GREEN)).child("测试通过"))
                    })
                    .when_some(rejected, |row, (_, timed_out)| {
                        row.child(div().text_color(color(theme::RED)).child(if timed_out {
                            "测试超时"
                        } else {
                            "测试未通过"
                        }))
                    }),
            )
    };
    let bubble = |text: String| {
        div()
            .self_end()
            .max_w(relative(0.82))
            .px(px(16.))
            .py(px(10.))
            .bg(theme::alpha(theme::ACCENT, 0.18))
            .rounded(px(15.))
            .text_size(px(14.))
            .child(text)
    };
    let thread = v_flex()
        .w_full()
        .gap(px(12.))
        .pb(px(18.))
        .child(bubble(run.task.clone()));
    Some(
        thread
            .child(
                v_flex()
                    .id("isolated-run")
                    .test_support()
                    .border_1()
                    .border_color(color(theme::LINE))
                    .bg(color(theme::PANEL))
                    .rounded(px(11.))
                    .overflow_hidden()
                    .text_size(px(13.))
                    .child(header)
                    .child(body)
                    .when(ready || rejected.is_some(), |card| {
                        card.child(
                            h_flex()
                                .px(px(14.))
                                .py(px(10.))
                                .gap(px(8.))
                                .border_t_1()
                                .border_color(color(theme::LINE_SOFT))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .text_color(color(theme::MUTED))
                                        .child("基线 ")
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .child(run.base().to_owned()),
                                        )
                                        .child(format!(" · {} 个文件", run.files().len())),
                                )
                                .child(
                                    Button::new(if ready {
                                        "review-isolated"
                                    } else {
                                        "isolated-test-output"
                                    })
                                    .outline()
                                    .small()
                                    .tab_index(0)
                                    .icon(Icon::new(if ready {
                                        Lucide::Diff
                                    } else {
                                        Lucide::SquareTerminal
                                    }))
                                    .label(if ready {
                                        "审查补丁"
                                    } else {
                                        "查看测试输出"
                                    })
                                    .on_click(
                                        move |_, window, cx| {
                                            let target = target.clone();
                                            Workspace::with_global(
                                                window,
                                                cx,
                                                move |workspace, window, cx| {
                                                    workspace.open_history_review(
                                                        target,
                                                        ChangeScope::Isolated,
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            );
                                        },
                                    ),
                                ),
                        )
                    }),
            )
            .into_any_element(),
    )
}
