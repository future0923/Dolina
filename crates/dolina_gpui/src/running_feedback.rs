//! Indeterminate activity: a narrow band travels at the same pixel speed
//! through a glyph, short label, or the complete header of a tool call.

use std::{sync::OnceLock, time::Instant};

use gpui_kit::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, ParentElement as _, Pixels, SharedString,
    Styled as _, Window, canvas, div, fill, point, px, quad, size,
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

pub fn running_mark(edge: f32) -> AnyElement {
    static START: OnceLock<Instant> = OnceLock::new();
    canvas(
        |_, _, _| {},
        |bounds, _, window, cx| {
            let track = Bounds::new(
                point(bounds.origin.x, bounds.center().y - px(1.5)),
                size(bounds.size.width, px(3.)),
            );
            let idle = color(if cx.reduce_motion() {
                theme::SLATE
            } else {
                theme::MUTED
            });
            window.paint_quad(quad(
                track,
                px(1.5),
                idle,
                px(0.),
                gpui_kit::transparent_black(),
                gpui_kit::BorderStyle::Solid,
            ));
            if cx.reduce_motion() || !window.content_mask().bounds.intersects(&track) {
                return;
            }
            window.request_animation_frame();
            let elapsed = START.get_or_init(Instant::now).elapsed().as_secs_f32();
            for (clip, opacity) in band(track, elapsed) {
                let mut peak = color(theme::TEXT);
                peak.a *= opacity;
                window.paint_quad(fill(clip, peak));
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
    fn sweep_has_one_velocity_at_different_row_widths() {
        for width in [11., 56., 106., 750.] {
            assert_eq!(band_center(width, 0.), -78.);
            assert!((band_center(width, 0.2) - band_center(width, 0.1) - 30.).abs() < 0.01);
            let end = (width + 2. * HALF_BAND + GAP) / SPEED;
            assert!((band_center(width, end - 0.01) - (width + HALF_BAND - 3.)).abs() < 0.01);
        }
    }
}
