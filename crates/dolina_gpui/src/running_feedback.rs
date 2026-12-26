//! Indeterminate activity: compact spinning rings and a fixed-speed
//! highlight across labels or complete tool call headers.

use std::{f32::consts::TAU, sync::OnceLock, time::Instant};

use gpui_kit::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, ParentElement as _, PathBuilder, Pixels,
    SharedString, Styled as _, Window, canvas, div, point, px, quad, size,
};

use crate::theme::{self, color};

const SPEED: f32 = 300.;
const HALF_BAND: f32 = 18.;
const GAP: f32 = 60.;
const STRIPS: usize = 8;

fn band_center(width: f32, elapsed: f32) -> f32 {
    (elapsed * SPEED).rem_euclid(width + 2. * HALF_BAND + GAP) - HALF_BAND - GAP
}

fn band(bounds: Bounds<Pixels>, elapsed: f32) -> impl Iterator<Item = (Bounds<Pixels>, f32)> {
    let width = f32::from(bounds.size.width);
    let center = band_center(width, elapsed);
    let stride = 2. * HALF_BAND / STRIPS as f32;
    (0..STRIPS).filter_map(move |index| {
        let start = center - HALF_BAND + stride * index as f32;
        let left = start.clamp(0., width);
        let right = (start + stride).clamp(0., width);
        (right > left).then(|| {
            let opacity = 1. - ((start + stride * 0.5 - center) / HALF_BAND).abs();
            (
                Bounds::new(
                    point(bounds.origin.x + px(left), bounds.origin.y),
                    size(px(right - left), bounds.size.height),
                ),
                opacity,
            )
        })
    })
}

/// Use purely visual children in the painter. Layout and interaction belong
/// to the normal copy; only the highlight is drawn in the moving strips.
pub fn running_line(
    id: impl Into<ElementId>,
    content: impl Fn(bool) -> AnyElement + 'static,
) -> AnyElement {
    RunningLine {
        id: id.into(),
        base: content(false),
        highlight: Box::new(content),
    }
    .into_any_element()
}

pub fn running_label(id: impl Into<ElementId>, text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    running_line(id, move |lit| {
        div()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .text_color(color(if lit { theme::TEXT } else { theme::MUTED }))
            .child(text.clone())
            .into_any_element()
    })
}

struct RunningLine {
    id: ElementId,
    base: AnyElement,
    highlight: Box<dyn Fn(bool) -> AnyElement>,
}

impl Element for RunningLine {
    type RequestLayoutState = ();
    type PrepaintState = Vec<(Bounds<Pixels>, AnyElement)>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.base.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.base.prepaint(window, cx);
        if cx.reduce_motion() || !window.content_mask().bounds.intersects(&bounds) {
            return Vec::new();
        }
        let now = cx.background_executor().now();
        let elapsed = id.map_or(0., |id| {
            window.with_element_state(id, |started, _| {
                let started = started.unwrap_or(now);
                (
                    now.saturating_duration_since(started).as_secs_f32(),
                    started,
                )
            })
        });
        window.request_animation_frame();
        band(bounds, elapsed)
            .map(|(clip, opacity)| {
                // Match the base copy's available width and origin, including any
                // command ellipsis. The overlay paints only, with no hit targets.
                let mut overlay = div()
                    .w_full()
                    .opacity(opacity)
                    .child((self.highlight)(true))
                    .into_any_element();
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    overlay.prepaint_as_root(
                        bounds.origin,
                        size(
                            AvailableSpace::Definite(bounds.size.width),
                            AvailableSpace::MaxContent,
                        ),
                        window,
                        cx,
                    );
                });
                (clip, overlay)
            })
            .collect()
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        strips: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.base.paint(window, cx);
        for (clip, overlay) in strips {
            window.with_content_mask(Some(ContentMask { bounds: *clip }), |window| {
                overlay.paint(window, cx)
            });
        }
    }
}

/// The highlighted quarter starts at the top and turns clockwise every 800 ms.
fn spinner_angle(elapsed_seconds: f64) -> f32 {
    ((elapsed_seconds / 0.8).fract() as f32 - 0.375) * TAU
}

pub fn running_mark(edge: f32) -> AnyElement {
    static START: OnceLock<Instant> = OnceLock::new();
    canvas(
        |_, _, _| {},
        |bounds, _, window, cx| {
            if !window.content_mask().bounds.intersects(&bounds) {
                return;
            }
            let stroke = px(1.6);
            window.paint_quad(quad(
                bounds,
                bounds.size.width / 2.,
                gpui_kit::transparent_black(),
                stroke,
                color(theme::Tone::new(0x45454b, 0xd4d4db)),
                gpui_kit::BorderStyle::Solid,
            ));
            let elapsed = if cx.reduce_motion() {
                0.
            } else {
                window.request_animation_frame();
                START.get_or_init(Instant::now).elapsed().as_secs_f64()
            };
            let center = bounds.center();
            let radius = (bounds.size.width - stroke) / 2.;
            let (sin, cos) = spinner_angle(elapsed).sin_cos();
            let mut arc = PathBuilder::stroke(stroke);
            arc.move_to(center + point(radius * cos, radius * sin));
            arc.arc_to(
                point(radius, radius),
                px(0.),
                false,
                true,
                center + point(-radius * sin, radius * cos),
            );
            if let Ok(path) = arc.build() {
                window.paint_path(path, color(theme::SLATE));
            }
        },
    )
    .flex_none()
    .size(px(edge))
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_turns_clockwise_at_constant_speed_and_keeps_precision() {
        for (seconds, turns) in [
            (0., -0.375),
            (0.2, -0.125),
            (0.4, 0.125),
            (0.8, -0.375),
            (86400.2, -0.125),
        ] {
            assert!((spinner_angle(seconds) - turns * TAU).abs() < 0.0001);
        }
    }

    #[test]
    fn sweep_has_one_velocity_at_different_row_widths() {
        for width in [11., 56., 106., 750.] {
            assert_eq!(band_center(width, 0.), -78.);
            assert!((band_center(width, 0.2) - band_center(width, 0.1) - 30.).abs() < 0.01);
            let end = (width + 2. * HALF_BAND + GAP) / SPEED;
            assert!((band_center(width, end - 0.01) - (width + HALF_BAND - 3.)).abs() < 0.01);
        }
    }
}
