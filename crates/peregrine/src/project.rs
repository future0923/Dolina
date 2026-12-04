//! The shared add/edit project dialog.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EntityId, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};

use crate::store::{self, Project};
use crate::theme::{self, alpha, color};
use crate::widgets::{ghost_button, icon_button, primary_button};
use crate::workspace::Workspace;

pub fn open(
    project: Option<Project>,
    owned: Vec<(PathBuf, String)>,
    pane: Option<EntityId>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let editor = cx.new(|cx| ProjectEditor::new(project, owned, pane, window, cx));
    let body = editor.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        let confirm = body.clone();
        dialog
            .centered()
            .w(px(520.))
            .max_w((window.viewport_size().width - px(32.)).max(px(240.)))
            .p(px(18.))
            .rounded(px(16.))
            .bg(color(theme::DIALOG))
            .border_color(color(theme::MENU_BORDER))
            .close_button(false)
            .entrance(DialogEntrance::Fade)
            .on_ok(move |_, window, cx| {
                confirm.update(cx, |editor, cx| {
                    if editor.pick_focus.is_focused(window) {
                        editor.pick(window, cx);
                    } else if editor.name.focus_handle(cx).is_focused(window) {
                        editor.save(window, cx);
                    }
                });
                false
            })
            .child(body.clone())
    });
    window.defer(cx, move |window, cx| {
        let editor = editor.read(cx);
        // The dialog already owns focus. Only editing an existing name
        // transfers it to a child, never to an operation button.
        if editor.original.is_some() {
            editor.name.focus_handle(cx).focus(window, cx);
        }
    });
}

struct ProjectEditor {
    original: Option<PathBuf>,
    name: Entity<InputState>,
    pick_focus: FocusHandle,
    dirs: Vec<PathBuf>,
    owned: Vec<(PathBuf, String)>,
    pane: Option<EntityId>,
    name_touched: bool,
    suggested: String,
    picking: bool,
    saving: bool,
    error: Option<String>,
    _subscription: Subscription,
}

impl ProjectEditor {
    fn new(
        project: Option<Project>,
        owned: Vec<(PathBuf, String)>,
        pane: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = project.as_ref().map(Project::name).unwrap_or_default();
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(value)
                .placeholder("选好目录后自动填写")
        });
        let subscription =
            cx.subscribe_in(
                &name,
                window,
                |this, input, event, window, cx| match event {
                    InputEvent::Change => {
                        let value = input.read(cx).value();
                        if value.as_ref() != this.suggested {
                            this.name_touched = !value.trim().is_empty();
                        }
                        this.error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    _ => {}
                },
            );
        Self {
            original: project.as_ref().map(|p| p.cwd.clone()),
            name,
            pick_focus: cx.focus_handle(),
            dirs: project
                .as_ref()
                .map(Project::directories)
                .unwrap_or_default(),
            owned,
            pane,
            name_touched: project.is_some(),
            suggested: String::new(),
            picking: false,
            saving: false,
            error: None,
            _subscription: subscription,
        }
    }

    fn duplicate(&self) -> Option<&str> {
        let main = self.dirs.first()?;
        self.owned
            .iter()
            .find(|(path, _)| path == main && Some(path) != self.original.as_ref())
            .map(|(_, name)| name.as_str())
    }

    fn can_save(&self, cx: &gpui_kit::App) -> bool {
        !self.picking
            && !self.saving
            && !self.dirs.is_empty()
            && self.duplicate().is_none()
            && !self.name.read(cx).value().trim().is_empty()
    }

    fn dirs_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.name_touched {
            self.suggested = self
                .dirs
                .first()
                .map(|path| store::project_name(path))
                .unwrap_or_default();
            self.name.update(cx, |input, cx| {
                input.set_value(self.suggested.clone(), window, cx)
            });
        }
        self.error = None;
        cx.notify();
    }

    fn pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking {
            return;
        }
        self.picking = true;
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("添加目录".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = selection.await;
            let paths = match result {
                Ok(Ok(Some(paths))) => {
                    cx.background_spawn(async move {
                        paths
                            .into_iter()
                            .filter_map(|p| p.canonicalize().ok())
                            .filter(|p| p.is_dir())
                            .collect::<Vec<_>>()
                    })
                    .await
                }
                _ => Vec::new(),
            };
            this.update_in(cx, |this, window, cx| {
                this.picking = false;
                for path in paths {
                    if !this.dirs.contains(&path) {
                        this.dirs.push(path);
                    }
                }
                this.dirs_changed(window, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_save(cx) {
            return;
        }
        self.saving = true;
        let name = self.name.read(cx).value().to_string();
        let (original, dirs, pane) = (self.original.clone(), self.dirs.clone(), self.pane);
        let editor = cx.entity();
        Workspace::with_global(window, cx, move |workspace, window, cx| {
            match workspace.save_project(original, name, dirs, pane, window, cx) {
                Ok(()) => window.close_dialog(cx),
                Err(error) => editor.update(cx, |editor, cx| {
                    editor.saving = false;
                    editor.error = Some(error);
                    cx.notify();
                }),
            }
        });
    }
}

pub fn main_badge() -> impl IntoElement {
    h_flex()
        .flex_none()
        .h(px(19.))
        .px(px(7.))
        .rounded(px(6.))
        .text_size(px(11.))
        .text_color(color(theme::ACCENT_TEXT))
        .bg(alpha(theme::ACCENT, 0.12))
        .child("主目录")
}

pub fn display_path(path: &Path) -> String {
    path.strip_prefix(store::home_dir())
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| format!("~/{}", p.display()))
        .unwrap_or_else(|| path.display().to_string())
}

impl Render for ProjectEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editing = self.original.is_some();
        let name_focused = self.name.focus_handle(cx).contains_focused(window, cx);
        let duplicate = self.duplicate();
        let disabled = !self.can_save(cx);
        let hint = self.error.clone().or_else(|| {
            duplicate.map(|owner| {
                format!(
                    "{} 已经是「{owner}」的主目录了，换一个主目录。",
                    display_path(&self.dirs[0])
                )
            })
        });
        let field = |label| {
            div()
                .text_color(color(theme::MUTED))
                .text_size(px(12.5))
                .mb(px(6.))
                .child(label)
        };
        v_flex()
            .child(h_flex().gap(px(8.)).text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
                .child(Icon::new(if editing { Lucide::Cog } else { Lucide::FolderPlus }).size(px(16.)))
                .child(if editing { "编辑项目" } else { "添加项目" }))
            .child(v_flex().mt(px(16.)).child(field("名称")).child(
                h_flex().h(px(36.)).rounded(px(10.)).bg(color(theme::DIALOG_FIELD)).border_1()
                    .border_color(color(if name_focused { theme::BORDER_HOVER } else { theme::LINE }))
                    .child(Input::new(&self.name).appearance(false).text_size(px(13.5)).aria_label("名称")),
            ))
            .child(v_flex().mt(px(16.)).child(field("目录")).child(
                v_flex().id("project-dirs").max_h(px(192.)).overflow_y_scroll().rounded(px(10.)).border_1()
                    .border_color(if duplicate.is_some() { alpha(theme::RED, 0.55) } else { color(theme::LINE) }).bg(color(theme::DIALOG_FIELD))
                    .when(self.dirs.is_empty(), |list| list.child(h_flex().h(px(38.)).px(px(12.))
                        .text_size(px(13.)).text_color(color(theme::FAINT)).child("还没有目录，点下面添加，可以一次选多个")))
                    .children(self.dirs.iter().enumerate().map(|(index, path)| {
                        h_flex().id(("project-dir", index)).group("project-dir").h(px(38.)).flex_none().pl(px(12.)).pr(px(6.)).gap(px(8.))
                            .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
                            .child(Icon::new(Lucide::Folder).size(px(14.)).text_color(color(theme::MUTED)))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
                                .font_family("IBM Plex Mono").text_size(px(12.5))
                                .text_color(color(if index == 0 && duplicate.is_some() { theme::RED } else { theme::TEXT }))
                                .child(display_path(path)))
                            .when(index == 0, |row| row.child(div().mr(px(4.)).child(main_badge())))
                            .when(index > 0, |row| row.child(ghost_button(("project-main", index), "设为主目录")
                                .h(px(24.)).px(px(8.)).text_size(px(12.)).invisible().group_hover("project-dir", |style| style.visible())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let dir = this.dirs.remove(index);
                                    this.dirs.insert(0, dir);
                                    this.dirs_changed(window, cx);
                                }))))
                            .child(icon_button(("project-remove-dir", index), Lucide::X, 24.)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.dirs.remove(index);
                                    this.dirs_changed(window, cx);
                                })))
                    })),
            ).child(
                h_flex().mt(px(8.)).child(
                    Button::new("project-pick").ghost().track_focus(&self.pick_focus)
                        .h(px(30.)).px(px(10.)).text_size(px(13.))
                        .icon(Icon::new(Lucide::Plus).size(px(14.))).label("添加目录…")
                        .on_click(cx.listener(|this, _, window, cx| this.pick(window, cx))),
                ),
            ).child(div().mt(px(6.)).text_size(px(12.)).text_color(color(if hint.is_some() { theme::RED } else { theme::FAINT }))
                .child(hint.unwrap_or_else(|| "对话在主目录里运行。所有目录里的文件都能用 @ 引用，模型也能读写。".into()))))
            .child(h_flex().justify_end().mt(px(18.)).gap(px(8.))
                .child(ghost_button("project-cancel", "取消").on_click(|_, window, cx| window.close_dialog(cx)))
                .child(primary_button("project-save", if editing { "保存" } else { "添加" }).child(div().opacity(0.7).child("⏎"))
                    .when(disabled, |button| button.opacity(0.4).cursor_default())
                    .when(!disabled, |button| button.on_click(cx.listener(|this, _, window, cx| this.save(window, cx))))))
    }
}
