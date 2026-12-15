//! Each live bar has its own render entity, scoped to the plugin surface.
use crate::theme::{self, color};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, RenderOnce,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

#[derive(IntoElement)]
pub struct Progress {
    pub id: String,
    pub target: Option<f32>,
    pub label: Option<String>,
}

impl RenderOnce for Progress {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let now = Instant::now();
        let bar = window.use_keyed_state(format!("plugin-progress-{}", self.id), cx, |_, _| Bar {
            since: now,
            from: self.target.unwrap_or_default(),
            target: self.target,
        });
        if bar.read(cx).target != self.target {
            bar.update(cx, |bar, cx| {
                bar.retarget(self.target, now);
                cx.notify();
            });
        }
        div()
            .id(format!("progress-{}", self.id))
            .w_full()
            .when_some(self.label, |row, label| row.aria_label(label))
            .child(bar)
    }
}

struct Bar {
    since: Instant,
    from: f32,
    target: Option<f32>,
}

impl Bar {
    fn retarget(&mut self, target: Option<f32>, now: Instant) {
        self.from = self.frame(now, false).1;
        self.target = target;
        self.since = now;
    }

    /// Left offset, width, and whether another frame is needed.
    fn frame(&self, now: Instant, reduced: bool) -> (f32, f32, bool) {
        let seconds = now.saturating_duration_since(self.since).as_secs_f32();
        let curve = |t| theme::ease(t, [0.2, 0.8, 0.2, 1.0]);
        match self.target {
            Some(to) if reduced || seconds >= 0.45 || self.from == to => (0., to, false),
            Some(to) => (
                0.,
                self.from + (to - self.from) * curve(seconds / 0.45),
                true,
            ),
            None if reduced => (0.34, 0.32, false),
            None => (
                0.32 * (-1.1 + 4.3 * curve((seconds / 1.3).fract())),
                0.32,
                true,
            ),
        }
    }
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (offset, width, animate) = self.frame(Instant::now(), cx.reduce_motion());
        if animate {
            window.request_animation_frame();
        }
        div()
            .relative()
            .h(px(4.))
            .w_full()
            .overflow_hidden()
            .rounded(px(2.))
            .bg(color(theme::TRACK))
            .child(
                div()
                    .absolute()
                    .left(relative(offset))
                    .w(relative(width))
                    .h_full()
                    .rounded(px(2.))
                    .bg(color(theme::ACCENT)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_target_keeps_current_width_and_stops_frames_at_rest() {
        let now = Instant::now();
        let mut bar = Bar {
            since: now,
            from: 0.1,
            target: Some(0.8),
        };
        let halfway = now + Duration::from_millis(225);
        let (_, width, moving) = bar.frame(halfway, false);
        assert!(moving && width > 0.45 && width < 0.8);
        bar.retarget(Some(0.96), halfway);
        assert_eq!(bar.frame(halfway, false), (0., width, true));
        assert_eq!(bar.frame(halfway, true), (0., 0.96, false));
        assert_eq!(
            bar.frame(halfway + Duration::from_millis(451), false),
            (0., 0.96, false)
        );
        bar.retarget(None, halfway);
        assert!(!bar.frame(halfway, true).2);
        assert!(bar.frame(halfway, false).2);
    }
}

/// A status strip with independent segments. One view per strip animates the
/// visible segments without rebuilding the owner's controls on every frame.
#[derive(IntoElement)]
pub struct SegmentedProgress {
    pub id: String,
    pub segments: Vec<Segment>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Segment {
    pub color: gpui_kit::Hsla,
    pub pulsing: bool,
}

#[derive(Clone, Copy)]
struct Transition {
    from: gpui_kit::Hsla,
    target: Segment,
    changed: Instant,
}

impl Transition {
    fn color_at(self, now: Instant) -> gpui_kit::Hsla {
        let elapsed = now.saturating_duration_since(self.changed).as_secs_f32();
        if elapsed >= 0.3 || self.from == self.target.color {
            return self.target.color;
        }
        let progress = theme::ease(elapsed / 0.3, [0.25, 0.1, 0.25, 1.]);
        self.from.blend(self.target.color.opacity(progress))
    }
}

#[derive(Default)]
struct Strip {
    entered: Option<Instant>,
    cells: Vec<Transition>,
}

impl Strip {
    fn retarget(&mut self, segments: &[Segment], now: Instant) {
        self.entered.get_or_insert(now);
        self.cells.truncate(segments.len());
        for (index, &target) in segments.iter().enumerate() {
            if let Some(cell) = self.cells.get_mut(index) {
                if cell.target != target {
                    cell.from = cell.color_at(now);
                    cell.changed = now;
                    cell.target = target;
                }
            } else {
                self.cells.push(Transition {
                    from: target.color,
                    target,
                    changed: now,
                });
            }
        }
    }

    /// Fractional width, color, and whether to schedule another frame.
    fn frame(&self, index: usize, now: Instant, reduced: bool) -> (f32, gpui_kit::Hsla, bool) {
        let cell = self.cells[index];
        if reduced {
            return (1., cell.target.color, false);
        }
        let elapsed = now.saturating_duration_since(cell.changed).as_secs_f32();
        let color = cell.color_at(now);
        if cell.target.pulsing {
            let cycle = 1. - (elapsed.fract() * 2. - 1.).abs();
            let pulse = theme::ease(cycle, [0.42, 0., 0.58, 1.]);
            return (1., color.opacity(1. - 0.6 * pulse), true);
        }
        let age = now
            .saturating_duration_since(self.entered.unwrap_or(now))
            .as_secs_f32();
        let phase = ((age - index as f32 * 0.022) / 0.35).clamp(0., 1.);
        let width = theme::ease(phase, [0.2, 0.8, 0.2, 1.]);
        (
            width,
            color.opacity(width),
            phase < 1. || (cell.from != cell.target.color && elapsed < 0.3),
        )
    }
}

impl RenderOnce for SegmentedProgress {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let strip = window.use_keyed_state(self.id, cx, |_, _| Strip::default());
        if !strip
            .read(cx)
            .cells
            .iter()
            .map(|cell| &cell.target)
            .eq(&self.segments)
        {
            strip.update(cx, |strip, cx| {
                strip.retarget(&self.segments, Instant::now());
                cx.notify();
            });
        }
        strip
    }
}

impl Render for Strip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::fill;
        let strip = Strip {
            entered: self.entered,
            cells: self.cells.clone(),
        };
        gpui_kit::canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if strip.cells.is_empty() || !window.content_mask().bounds.intersects(&bounds) {
                    return;
                }
                let now = Instant::now();
                let count = strip.cells.len() as f32;
                let gap = 3f32.min(f32::from(bounds.size.width) / count * 0.5);
                let width = ((f32::from(bounds.size.width) - gap * (count - 1.)) / count).max(0.);
                let mut animate = false;
                for index in 0..strip.cells.len() {
                    let (fraction, ink, next) = strip.frame(index, now, cx.reduce_motion());
                    animate |= next;
                    if fraction <= 0. {
                        continue;
                    }
                    let mut cell = bounds;
                    cell.origin.x += px((width + gap) * index as f32);
                    cell.size.width = px(width * fraction);
                    window.paint_quad(fill(cell, ink).corner_radii(px(2.)));
                }
                if animate {
                    window.request_animation_frame();
                }
            },
        )
        .w_full()
        .h(px(8.))
    }
}

#[cfg(test)]
mod segment_tests {
    use super::*;

    #[test]
    fn strip_staggers_only_on_entry_and_stops_on_settled_colors() {
        let mut strip = Strip::default();
        let now = Instant::now();
        let off = Segment {
            color: color(theme::TRACK),
            pulsing: false,
        };
        let active = Segment {
            color: color(theme::ACCENT),
            pulsing: true,
        };
        let done = Segment {
            color: color(theme::GREEN),
            pulsing: false,
        };
        let at = |ms| now + Duration::from_millis(ms);
        strip.retarget(&[off, off], now);
        assert!(strip.frame(0, at(20), false).0 > 0.);
        assert_eq!(strip.frame(1, at(20), false).0, 0.);
        assert!(!strip.frame(1, at(380), false).2);
        strip.retarget(&[active, off], at(500));
        let pulse = strip.frame(0, at(1000), false);
        assert!((pulse.1.a - 0.4).abs() < 0.001 && pulse.2);
        assert_eq!(strip.frame(0, at(1000), true), (1., active.color, false));
        strip.retarget(&[done, off], at(1100));
        assert_eq!(strip.frame(0, at(1100), false).1, active.color);
        let (width, mid, animate) = strip.frame(0, at(1200), false);
        assert!(animate && width == 1. && mid != active.color && mid != done.color);
        assert!(!strip.frame(1, at(1200), false).2);
        assert_eq!(strip.frame(0, at(1400), false), (1., done.color, false));
    }
}
