use agent_core::AgentCommand;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{InlineToken, InputContent};
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{App, Div, Hsla, ParentElement as _, SharedString, Styled as _, div, px, rgb};

use crate::host::AgentHost;
use crate::session::Session;
use crate::theme::{self, alpha};

pub fn available(session: &Session, cx: &App) -> bool {
    session.agent.adapter().has_project_commands() || !suggestion_commands(session, cx).is_empty()
}

pub fn commands<'a>(session: &'a Session, cx: &'a App) -> &'a [AgentCommand] {
    let live = &session.state().commands;
    if !live.is_empty() {
        return live;
    }
    suggestion_commands(session, cx)
}

pub fn suggestion_commands<'a>(session: &'a Session, cx: &'a App) -> &'a [AgentCommand] {
    if !session.agent.adapter().has_project_commands() && !session.state().commands.is_empty() {
        return &session.state().commands;
    }
    if session.agent.adapter().has_project_commands()
        && let Some((cwd, commands)) = &session.project_commands
        && cwd == &session.cwd
    {
        return commands;
    }
    &cx.global::<AgentHost>().get(session.agent).commands
}

const TOKEN_ID: &str = "peregrine:slash:";

#[derive(Clone, Copy)]
pub struct Look {
    pub icon: Lucide,
    pub hue: u32,
    pub ink: Hsla,
}

pub fn look(name: &str) -> Look {
    let has = |terms: &[&str]| terms.iter().any(|term| name.contains(term));
    let (icon, hue, dark, light) = if name.starts_with("skill:") {
        (Lucide::Sparkle, 0xf472b6, 0xf9a8d4, 0xbe185d)
    } else if has(&["review", "diff"]) {
        (Lucide::GitCompare, 0x60a5fa, 0x93c5fd, 0x1d5cc8)
    } else if name == "init" || has(&["setup"]) {
        (Lucide::WandSparkles, 0xf2b33d, 0xf6c869, 0x9a6300)
    } else if has(&["goal", "plan"]) {
        (Lucide::Target, 0x4ac88c, 0x86e1b0, 0x158048)
    } else if has(&["compact", "compress"]) {
        (Lucide::ChevronsDownUp, 0xa78bfa, 0xc4b5fd, 0x6d40d9)
    } else if has(&["automation", "schedule", "cron"]) {
        (Lucide::Clock, 0x2dc8b9, 0x78e1d4, 0x0f766e)
    } else if has(&["release", "notes", "changelog"]) {
        (Lucide::Tag, 0xf2b33d, 0xf6c869, 0x9a6300)
    } else if has(&["check", "test", "lint"]) {
        (Lucide::CircleCheck, 0x4ac88c, 0x86e1b0, 0x158048)
    } else {
        (Lucide::Command, 0x9696a2, 0xcdcdd6, 0x52525b)
    };
    Look { icon, hue, ink: rgb(if theme::is_dark() { dark } else { light }).into() }
}

pub fn token_name(token: &InlineToken) -> Option<&str> {
    token.id().strip_prefix(TOKEN_ID)
}

pub fn leading<'a>(text: &str, commands: &'a [AgentCommand]) -> Option<(&'a AgentCommand, usize)> {
    let bare = text.strip_prefix('/')?;
    let end = bare.find(char::is_whitespace).unwrap_or(bare.len());
    let command = commands.iter().find(|command| command.name == bare[..end])?;
    Some((command, end + 1))
}

pub fn annotate(content: InputContent, command: &AgentCommand, end: usize) -> InputContent {
    let end = end + usize::from(content.text().as_bytes().get(end) == Some(&b' '));
    let token = InlineToken::new(format!("{TOKEN_ID}{}", command.name), content.text()[..end].to_owned())
        .with_label(command.name.clone());
    content.clone().with_token(0..end, token).unwrap_or(content)
}

pub fn chip(name: &str, mono: SharedString, draft: bool, sent: bool, selected: bool, remove: bool) -> Div {
    let style = look(name);
    let height = if draft { 22. } else { 20. };
    let tile = if draft { 17. } else { 15. };
    h_flex().flex_none().min_w_0().h(px(height)).gap(px(5.)).pl(px(3.)).pr(px(8.))
        .rounded(px(if draft { 7. } else { 6. })).border_1()
        .border_color(alpha(style.hue, if selected { 0.78 } else { 0.30 }))
        .bg(if sent && theme::is_dark() { alpha(0, 0.24) } else { alpha(style.hue, 0.14) })
        .text_color(style.ink).font_family(mono).text_size(px(if draft { 13. } else { 12.5 }))
        .child(h_flex().flex_none().size(px(tile)).justify_center().rounded(px(5.))
            .bg(alpha(style.hue, 0.22)).child(Icon::new(if remove { Lucide::X } else { style.icon }).size(px(11.))))
        .child(div().min_w_0().truncate().child(name.to_owned()))
}
