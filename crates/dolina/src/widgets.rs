//! Small building blocks shared by the window and its panes.

use std::cell::Cell;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{Icon, Selectable, h_flex};
use gpui_kit::{
    AnyElement, App, Div, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, RenderOnce,
    ScrollHandle, Stateful, StatefulInteractiveElement as _, Styled as _, Window, canvas, div, point, px,
};

use crate::theme::{self, color};

pub(crate) fn reader_scrollbar(scroll: &ScrollHandle) -> Scrollbar {
    Scrollbar::vertical(scroll).mode(ScrollbarMode::Always).styles(|styles| {
        styles.track(|style| style.width(px(8.)).bg(gpui_kit::transparent_black()))
            .thumb(|style| style.width(px(4.)).inset(px(2.)).radius(px(6.)).bg(color(theme::FAINT)))
    })
}

/// Route the wheel inside a clipped answer before the enclosing virtual list
/// handles it. GPUI's virtual list has its own scroll listener.
pub(crate) fn reader_wheel_layer(scroll: &ScrollHandle) -> impl IntoElement {
    let scroll = scroll.clone();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui_kit::HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let scroll = scroll.clone();
            window.on_mouse_event(move |event: &gpui_kit::ScrollEvent, phase, window, cx| {
                if !phase.capture() || !hitbox.should_handle_scroll(window) { return; }
                let offset = scroll.offset();
                let delta = event.delta.pixel_delta(window.line_height()).y;
                let max = scroll.max_offset().y;
                let next = (offset.y + delta).clamp(-max, px(0.));
                if next != offset.y {
                    scroll.set_offset(point(offset.x, next));
                    cx.stop_propagation();
                    window.refresh();
                }
            });
        },
    ).absolute().top_0().left_0().size_full()
}

/// Explicit keyboard scrolling for the focusable reader regions (buttons still
/// receive their own activation keys).
pub(crate) fn scroll_reader(event: &gpui_kit::KeyDownEvent, scroll: &ScrollHandle, window: &mut Window, cx: &mut App) {
    let step = (scroll.bounds().size.height - px(28.)).max(px(28.));
    let offset = scroll.offset();
    let max = scroll.max_offset().y;
    let y = match event.keystroke.key.as_str() {
        "up" => offset.y + px(34.),
        "down" => offset.y - px(34.),
        "pageup" => offset.y + step,
        "pagedown" => offset.y - step,
        "home" => px(0.),
        "end" => -max,
        _ => return,
    };
    scroll.set_offset(point(offset.x, y.clamp(-max, px(0.))));
    cx.stop_propagation();
    window.refresh();
}

/// A popover or menu trigger built from plain elements. `build` receives
/// whether the popup is open so the trigger can stay highlighted.
#[derive(IntoElement)]
pub struct Trigger {
    open: bool,
    build: Box<dyn FnOnce(bool) -> AnyElement>,
}

impl Trigger {
    pub fn new(build: impl FnOnce(bool) -> AnyElement + 'static) -> Self {
        Trigger { open: false, build: Box::new(build) }
    }
}

impl Selectable for Trigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl RenderOnce for Trigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        (self.build)(self.open)
    }
}


/// A square icon button in the prototype's `.icon-btn` style.
pub fn icon_button(id: impl Into<gpui_kit::ElementId>, glyph: Lucide, size: f32) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .size(px(size))
        .justify_center()
        .rounded(px(7.))
        .text_color(color(theme::MUTED))
        .cursor_pointer()
        .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
        .child(Icon::new(glyph).size(px(if size < 26. { 13. } else { 16. })))
}

/// The prototype's `.b` button: raised, bordered, 32px high.
pub fn plain_button(id: impl Into<gpui_kit::ElementId>, label: impl Into<gpui_kit::SharedString>) -> Stateful<Div> {
    button_base(id, label)
        .bg(color(theme::RAISED))
        .border_color(color(theme::LINE))
        .text_color(color(theme::TEXT_2))
        .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(theme::BORDER_HOVER)))
}

/// Shape shared by the `.b` buttons. GPUI allows one hover style per element, so each variant adds its own.
fn button_base(id: impl Into<gpui_kit::ElementId>, label: impl Into<gpui_kit::SharedString>) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .h(px(32.))
        .px(px(14.))
        .gap(px(8.))
        .rounded(px(9.))
        .border_1()
        .text_size(px(13.5))
        .whitespace_nowrap()
        .cursor_pointer()
        .child(label.into())
}

pub fn primary_button(id: impl Into<gpui_kit::ElementId>, label: impl Into<gpui_kit::SharedString>) -> Stateful<Div> {
    button_base(id, label)
        .bg(color(theme::ACCENT))
        .border_color(color(theme::ACCENT))
        .text_color(color(theme::ACCENT_INK))
        .hover(|style| style.bg(color(0xf6c058)).border_color(color(theme::ACCENT)))
}

pub fn ghost_button(id: impl Into<gpui_kit::ElementId>, label: impl Into<gpui_kit::SharedString>) -> Stateful<Div> {
    button_base(id, label)
        .bg(gpui_kit::transparent_black())
        .border_color(gpui_kit::transparent_black())
        .text_color(color(theme::MUTED))
        .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)).border_color(gpui_kit::transparent_black()))
}

pub use crate::running_feedback::{running_label, running_mark};

thread_local! {
    static WINDOW_MOVE: Cell<bool> = const { Cell::new(false) };
}

/// Let an empty strip of the window move it, like a native title bar.
pub fn window_drag_area(element: Stateful<Div>) -> Stateful<Div> {
    if cfg!(target_os = "windows") {
        return element.window_control_area(gpui_kit::WindowControlArea::Drag);
    }
    element
        .on_mouse_down(MouseButton::Left, |_, window, _| WINDOW_MOVE.set(!window.default_prevented()))
        .on_mouse_up(MouseButton::Left, |_, _, _| WINDOW_MOVE.set(false))
        .on_mouse_move(|event, window, _| {
            if event.pressed_button != Some(MouseButton::Left) {
                WINDOW_MOVE.set(false);
            } else if WINDOW_MOVE.replace(false) {
                window.start_window_move();
            }
        })
        .on_click(|event, window, _| {
            if event.click_count() != 2 {
                return;
            }
            if cfg!(target_os = "macos") {
                window.titlebar_double_click();
            } else {
                window.zoom_window();
            }
        })
}

/// Minimize, maximize and close for platforms where the app draws them.
pub fn window_controls() -> Option<AnyElement> {
    if cfg!(target_os = "macos") {
        return None;
    }
    let control = |id: &'static str, glyph: Lucide, area: gpui_kit::WindowControlArea| {
        let button = icon_button(id, glyph, 30.).window_control_area(area);
        if cfg!(target_os = "linux") {
            button.on_click(move |_, window, _| match area {
                gpui_kit::WindowControlArea::Min => window.minimize_window(),
                gpui_kit::WindowControlArea::Max => window.zoom_window(),
                _ => window.remove_window(),
            })
        } else {
            button
        }
    };
    Some(
        h_flex()
            .gap(px(2.))
            .ml(px(6.))
            .child(control("window-min", Lucide::Minus, gpui_kit::WindowControlArea::Min))
            .child(control("window-max", Lucide::Maximize, gpui_kit::WindowControlArea::Max))
            .child(control("window-close", Lucide::X, gpui_kit::WindowControlArea::Close))
            .into_any_element(),
    )
}

/// A 30×18 toggle switch.
pub fn switch(on: bool) -> Div {
    div()
        .relative()
        .flex_none()
        .w(px(30.))
        .h(px(18.))
        .rounded(px(9.))
        .bg(color(if on { theme::ACCENT } else { theme::SWITCH_OFF }))
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(if on { 14. } else { 2. }))
                .size(px(14.))
                .rounded_full()
                .bg(if on { color(0xffffff) } else { color(theme::SWITCH_KNOB) }),
        )
}

/// Slides a panel open or closed whenever the side it should be on flips.
pub struct Reveal {
    shown: bool,
    changed: Option<Instant>,
}

impl Reveal {
    pub fn new(shown: bool) -> Self {
        Reveal { shown, changed: None }
    }

    /// How open the panel is, 0 to 1, now that `shown` is where it should end up.
    pub fn amount(&mut self, shown: bool, window: &mut Window, cx: &App) -> f32 {
        if shown != self.shown {
            self.shown = shown;
            self.changed = Some(Instant::now());
        }
        let progress = entrance(self.changed, Duration::from_millis(280), window, cx);
        if shown { progress } else { 1. - progress }
    }
}

/// How far an animation that started at `started` has come, eased from 0 to 1.
/// While it runs it asks for the next frame, so callers only draw with the value.
/// `None` means nothing is animating.
pub fn entrance(started: Option<Instant>, duration: Duration, window: &mut Window, cx: &App) -> f32 {
    let Some(started) = started.filter(|_| !cx.reduce_motion()) else {
        return 1.;
    };
    let linear = started.elapsed().as_secs_f32() / duration.as_secs_f32();
    if linear >= 1. {
        return 1.;
    }
    window.request_animation_frame();
    // Close to the design's cubic-bezier(.2, .8, .2, 1): fast start, long settle.
    1. - (1. - linear).powi(4)
}
