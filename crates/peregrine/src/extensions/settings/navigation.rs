use std::{cell::Cell, rc::Rc, time::Instant};

use super::*;

pub(crate) struct Jump {
    pub(crate) tab: SettingsTab,
    id: String,
    queued: Rc<Cell<bool>>,
    focus: FocusHandle,
    entered: Instant,
}

pub(super) fn go(tab: SettingsTab, id: String, window: &mut Window, cx: &mut App) {
    Workspace::with_global(window, cx, move |workspace, window, cx| {
        show(workspace, tab, id, window, cx);
    });
}

pub(super) fn show(
    workspace: &mut Workspace,
    tab: SettingsTab,
    id: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.show_settings(tab, window, cx);
    workspace.extension_jump = Some(Jump {
        tab,
        id,
        queued: Rc::new(Cell::new(false)),
        focus: cx.focus_handle(),
        entered: Instant::now(),
    });
    cx.notify();
}

pub(super) fn matches(workspace: &Workspace, tab: SettingsTab, id: &str) -> bool {
    workspace
        .extension_jump
        .as_ref()
        .is_some_and(|jump| jump.tab == tab && jump.id == id)
}

pub(in crate::extensions) fn target(
    workspace: &Workspace,
    tab: SettingsTab,
    id: &str,
    content: AnyElement,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let Some(jump) = workspace
        .extension_jump
        .as_ref()
        .filter(|_| matches(workspace, tab, id))
    else {
        return content;
    };
    let row = ScrollHandle::new();
    let focus = jump.focus.clone();
    if !jump.queued.replace(true) {
        let (row, focus, scroll) = (
            row.clone(),
            focus.clone(),
            workspace.settings_scroll.clone(),
        );
        let requested = jump.queued.clone();
        window.on_next_frame(move |window, cx| {
            Workspace::with_global(window, cx, move |workspace, window, cx| {
                if !workspace
                    .extension_jump
                    .as_ref()
                    .is_some_and(|jump| Rc::ptr_eq(&jump.queued, &requested))
                {
                    return;
                }
                let desired =
                    scroll.offset().y + scroll.bounds().center().y - row.bounds().center().y;
                scroll.set_offset(gpui_kit::point(
                    scroll.offset().x,
                    desired.clamp(-scroll.max_offset().y, px(0.)),
                ));
                window.focus(&focus, cx);
            });
        });
    }
    let elapsed = jump.entered.elapsed().as_secs_f32();
    let fade = if cx.reduce_motion() { 0. } else { (1. - (elapsed - 0.49).max(0.) / 0.91).clamp(0., 1.) };
    if fade > 0. {
        window.request_animation_frame();
    }
    div()
        .id(format!("extension-setting-target-{id}"))
        .test_support()
        .track_scroll(&row)
        .track_focus(&focus)
        .rounded(px(9.))
        .bg(theme::alpha(theme::ACCENT, 0.07 * fade))
        .child(content)
        .into_any_element()
}

pub(super) fn link(
    id: String,
    icon: IconName,
    label: String,
    tab: SettingsTab,
    target: String,
) -> AnyElement {
    let keyboard = target.clone();
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .gap(px(5.))
        .px(px(4.))
        .rounded(px(6.))
        .text_size(px(12.))
        .text_color(color(theme::MUTED))
        .cursor_pointer()
        .hover(|row| row.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
        .focus_visible(|row| row.bg(color(theme::HOVER)))
        .child(Icon::new(icon).size(px(12.)))
        .child(label)
        .on_click(move |_, window, cx| go(tab, target.clone(), window, cx))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                go(tab, keyboard.clone(), window, cx);
            }
        })
        .into_any_element()
}

pub(super) fn source(library: &Library, owner: Option<&str>) -> Option<AnyElement> {
    let plugin = library
        .plugins
        .iter()
        .find(|plugin| Some(plugin.id.as_str()) == owner)?;
    Some(link(
        format!("source-{}", plugin.id),
        IconName::Grid2x2,
        format!("插件「{}」", plugin.name),
        SettingsTab::Plugins,
        plugin.id.clone(),
    ))
}
