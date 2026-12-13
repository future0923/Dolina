//! A trusted page implemented entirely in a plugin crate.
use gpui::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Role, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    assets::IconName,
    component::{Icon, h_flex, v_flex},
    div,
    prelude::FluentBuilder as _,
    px,
};
use peregrine_gpui::{Host, Page, Plugin, gpui};

pub static PLUGIN: Plugin = Plugin {
    id: "native.project",
    name: "项目目录",
    icon: IconName::Folder,
    about: "查看当前对话所属项目的主目录和附加目录。",
    pages: &[Page {
        id: "directories",
        title: "项目目录",
        mount: |host, _, cx| {
            cx.new(|cx| Directories {
                host,
                expanded: false,
                focus: cx.focus_handle(),
            })
            .into()
        },
    }],
};

struct Directories {
    host: Host,
    expanded: bool,
    focus: gpui::FocusHandle,
}

impl Directories {
    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.expanded = !self.expanded;
        cx.notify();
    }
}

impl Render for Directories {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = (self.host.palette)();
        let pad = if window.viewport_size().width < px(760.) {
            20.
        } else {
            40.
        };
        div()
            .id("native-project-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(780.))
                    .mx_auto()
                    .px(px(pad))
                    .py(px(60.))
                    .gap(px(20.))
                    .text_color(colors.text)
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("项目目录"),
                    )
                    .child(self.directory_list(cx)),
            )
    }
}

impl Directories {
    fn directory_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = (self.host.palette)();
        let card = v_flex()
            .w_full()
            .min_w_0()
            .rounded(px(12.))
            .bg(colors.surface)
            .border_1()
            .border_color(colors.line)
            .text_size(px(13.))
            .text_color(colors.text);
        let Some(project) = &self.host.project else {
            return card
                .p(px(16.))
                .text_color(colors.muted)
                .child("打开项目中的对话后，可以在这里查看项目目录。");
        };
        let count = 1 + project.extra_dirs.len();
        let button = h_flex()
            .id("native-project-toggle")
            .test_support()
            .track_focus(&self.focus)
            .tab_index(0)
            .role(Role::Button)
            .aria_label("项目目录")
            .aria_expanded(self.expanded)
            .w_full()
            .gap(px(8.))
            .rounded(px(11.))
            .p(px(14.))
            .cursor_pointer()
            .hover(|el| el.bg(colors.hover))
            .focus_visible(|el| el.text_color(colors.accent_text))
            .child(
                Icon::new(if self.expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(13.)),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(project.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(colors.muted)
                    .child(format!("{count} 个目录")),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.toggle(cx);
            }));
        card.child(button).when(self.expanded, |el| {
            el.child(
                v_flex().id("native-project-paths").test_support().children(
                    std::iter::once(&project.root)
                        .chain(&project.extra_dirs)
                        .enumerate()
                        .map(|(index, path)| {
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(5.))
                                .p(px(14.))
                                .border_t_1()
                                .border_color(colors.line)
                                .child(div().text_size(px(12.)).text_color(colors.muted).child(
                                    if index == 0 {
                                        "主目录"
                                    } else {
                                        "附加目录"
                                    },
                                ))
                                .child(div().w_full().child(path.display().to_string()))
                        }),
                ),
            )
        })
    }
}
