//! A second page owner, deliberately reusing a local page ID from native-project.
use gpui::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestSupportExt as _, Window, assets::IconName, component::v_flex, div, px,
};
use peregrine_gpui::{Host, Page, Plugin, gpui};

pub static PLUGIN: Plugin = Plugin {
    id: "native.summary",
    name: "项目概况",
    about: "只读显示当前对话的项目范围。",
    icon: IconName::Folder,
    pages: &[Page {
        id: "directories",
        title: "项目概况",
        mount: |host, _, cx| cx.new(|_| Summary(host)).into(),
    }],
};

struct Summary(Host);

impl Render for Summary {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let colors = (self.0.palette)();
        let (title, detail) = match self.0.projects.current() {
            Some(project) => (
                project.name.clone(),
                format!("1 个主目录 · {} 个附加目录", project.extra_dirs.len()),
            ),
            None => (
                "当前对话没有项目".into(),
                "在项目中打开对话即可查看目录数量。".into(),
            ),
        };
        v_flex()
            .id("native-summary-page")
            .test_support()
            .w_full()
            .min_w_0()
            .max_w(px(780.))
            .mx_auto()
            .p(px(40.))
            .gap(px(12.))
            .text_color(colors.text)
            .child(
                div()
                    .truncate()
                    .text_size(px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(div().text_color(colors.muted).child(detail))
    }
}
