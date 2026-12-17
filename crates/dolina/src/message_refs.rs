use std::path::Path;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, InteractiveElement as _, IntoElement, ParentElement as _, Role, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px, relative,
};

use crate::{attachments, mention, theme::{self, alpha, color}};

pub fn body(text: &str, task: Option<&crate::extensions::plugin_task::Binding>, cwd: &Path, indexed: &[mention::File], queued: bool, commands: &[agent_core::AgentCommand], mono: gpui_kit::SharedString) -> AnyElement {
    let text = if queued { text.lines().find(|line| !line.trim().is_empty()).unwrap_or("").trim() } else { text };
    let reference = task.and_then(|task| crate::extensions::plugin_task::reference(&task.owner, &task.alias))
        .filter(|(_, name, _)| text.strip_prefix(name).is_some_and(|rest| rest.starts_with(' ')));
    let command = crate::slash::leading(text, commands);
    let rest = command.map_or(text, |(_, end)| text[end..].trim_start_matches([' ', '\t']));
    let text = reference.as_ref().map_or(rest, |(_, name, _)| &rest[name.len()+1..]);
    let refs = mention::references(text, cwd, indexed);
    if refs.is_empty() && command.is_none() && reference.is_none() {
        let label = div().min_w_0().child(text.to_owned());
        return if queued { label.truncate() } else { label }.into_any_element();
    }
    let mut lines = Vec::new();
    let mut line = Vec::new();
    if let Some((_, label, icon)) = reference {
        line.push(crate::slash::plugin_label(label, icon.as_deref(), false, false)
            .max_w_full().into_any_element());
    }
    if let Some((command, _)) = command {
        line.push(crate::slash::chip(&command.name, mono, false, !queued, false, false)
            .mr(px(4.)).max_w_full().id("message-command-chip").test_support().into_any_element());
    }
    let mut offset = 0;
    for (index, reference) in refs.into_iter().enumerate() {
        plain(&text[offset..reference.span.start], queued, false, &mut line, &mut lines);
        offset = reference.span.end;
        line.push(chip(index, reference, queued));
    }
    plain(&text[offset..], queued, true, &mut line, &mut lines);
    lines.push(line);
    let rows = lines.into_iter().map(|parts| {
        let row = h_flex().min_w_0().items_center().min_h(px(if queued { 19. } else { 22.4 }));
        if queued { row.overflow_hidden() } else { row.flex_wrap() }.children(parts)
    });
    v_flex().id("inline-references").min_w_0().children(rows).into_any_element()
}

fn plain(text: &str, queued: bool, last: bool, line: &mut Vec<AnyElement>, lines: &mut Vec<Vec<AnyElement>>) {
    if text.is_empty() { return; }
    if queued {
        line.push(div().min_w_0().max_w_full().truncate()
            .when(!last, |text| text.flex_none()).child(text.to_owned()).into_any_element());
        return;
    }
    for (index, segment) in text.split('\n').enumerate() {
        if index > 0 { lines.push(std::mem::take(line)); }
        let mut start = 0;
        for (end, _) in unicode_linebreak::linebreaks(segment) {
            if end > start {
                line.push(div().max_w_full().child(segment[start..end].to_owned()).into_any_element());
                start = end;
            }
        }
    }
}

fn chip(index: usize, reference: mention::Reference, queued: bool) -> AnyElement {
    let dark = theme::is_dark();
    let (ink, source, fill, hover, border) = match (queued, dark) {
        (true, true) => (0xa4caff, 0x9bacbf, alpha(theme::FILE_REF_FILL, 0.16), alpha(theme::FILE_REF_FILL, 0.26), alpha(theme::FILE_REF_BORDER, 0.18)),
        (true, false) => (0x215aa8, 0x556b87, color(theme::FILE_REF_FILL), alpha(0xdce9ff, 1.), color(theme::FILE_REF_BORDER)),
        (false, true) => (0xffdc9a, 0xc9b083, alpha(0, 0.22), alpha(0, 0.34), alpha(0xfbe9c4, 0.16)),
        (false, false) => (0x6b4a10, 0x8a6d3b, alpha(0xffffff, 0.62), alpha(0xffffff, 1.), alpha(0xebd29f, 1.)),
    };
    let path = reference.path;
    let title = path.display().to_string();
    let bounds = ScrollHandle::new();
    h_flex().id(("message-file-reference", index)).test_support()
        .track_scroll(&bounds)
        .role(Role::Button).aria_label(format!("查看 {title}")).tab_index(0)
        .flex_none().max_w(px(240.))
        .h(px(if queued { 18. } else { 19. })).mx(px(1.)).px(px(5.)).gap(px(3.))
        .border_1().border_color(border).rounded(px(5.)).bg(fill)
        .text_size(px(if queued { 12. } else { 13. })).text_color(gpui_kit::rgb(ink))
        .cursor_pointer().hover(move |style| style.bg(hover))
        .focus_visible(|style| style.border_color(color(theme::ACCENT)))
        .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
        .child(Icon::new(Lucide::File).size(px(11.)).flex_none().opacity(0.85))
        .child(div().min_w_0().truncate().child(reference.name))
        .when(!reference.source.is_empty(), |chip| chip.child(
            div().min_w_0().max_w(relative(0.5)).truncate().text_color(gpui_kit::rgb(source)).child(reference.source)))
        .on_click(move |_, window, cx| attachments::preview_reference(path.clone(), bounds.bounds(), window, cx))
        .into_any_element()
}
