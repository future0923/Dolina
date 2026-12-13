//! A standalone plugin fixture without access to the desktop application crate.
use gpui_kit::{AppContext as _, Context, IntoElement, ParentElement as _, Render, Window, div};
use peregrine_gpui::surface::Contribution;

const TITLE: &str = "Revision one";
struct Screen;

impl Render for Screen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(TITLE)
    }
}

pub const PAGE: Contribution = Contribution {
    plugin: "sample.build",
    server: "sample",
    page: "screen",
    title: TITLE,
    accepts: |_| true,
    mount: |_, _, cx| cx.new(|_| Screen).into(),
    user_actions: &[],
    progress: None,
    review: None,
    card: None,
    card_policy: None,
    settings: None,
    indicator: None,
};
