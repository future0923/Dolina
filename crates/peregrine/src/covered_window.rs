//! GPUI draws a window from its display link, which macOS stops while other
//! windows fully cover it. GPUI also builds the accessibility tree while it
//! draws, so an agent clicking or typing into a covered Peregrine window would
//! read the old tree and the old pixels until the window came forward. After
//! input reaches a covered window, ask AppKit to draw it for a short while.
use std::time::{Duration, Instant};

use gpui_kit::{App, DispatchPhase, Global, IntoElement, KeyDownEvent, MouseDownEvent, MouseUpEvent, Styled as _, Window, canvas};

/// How long drawing continues after the last input, which covers dialogs that
/// open with an animation or load before they show.
const SPAN: Duration = Duration::from_secs(2);
const INTERVAL: Duration = Duration::from_millis(50);

#[derive(Default)]
struct CoveredDraw {
    until: Option<Instant>,
}

impl Global for CoveredDraw {}

/// An empty element that watches the window's input while it paints.
pub(crate) fn watch_input() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, _, window, _| {
            window.on_mouse_event(|_: &MouseDownEvent, phase, window, cx| input(phase, window, cx));
            window.on_mouse_event(|_: &MouseUpEvent, phase, window, cx| input(phase, window, cx));
            window.on_key_event(|_: &KeyDownEvent, phase, window, cx| input(phase, window, cx));
        },
    )
    .absolute()
    .size_0()
}

fn input(phase: DispatchPhase, window: &mut Window, cx: &mut App) {
    if phase != DispatchPhase::Capture || window.is_visible() {
        return;
    }
    // AppKit displays at the end of this run loop turn, after the input is handled.
    native::draw_covered_windows();
    let state = cx.default_global::<CoveredDraw>();
    let running = state.until.is_some();
    state.until = Some(Instant::now() + SPAN);
    if running {
        return;
    }
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(INTERVAL).await;
            let keep = cx.update(|cx| {
                let state = cx.global_mut::<CoveredDraw>();
                if state.until.is_some_and(|until| Instant::now() < until) {
                    return true;
                }
                state.until = None;
                false
            });
            if !keep {
                break;
            }
            native::draw_covered_windows();
        }
    })
    .detach();
}

#[cfg(target_os = "macos")]
mod native {
    unsafe extern "C" {
        fn peregrine_draw_covered_windows();
    }

    pub(super) fn draw_covered_windows() {
        unsafe { peregrine_draw_covered_windows() }
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    pub(super) fn draw_covered_windows() {}
}
