//! Each live bar has its own render entity, scoped to the plugin surface.
use super::*;
use gpui_kit::RenderOnce;

#[derive(IntoElement)]
pub(crate) struct Progress {
    pub id: String,
    pub target: Option<f32>,
    pub label: Option<String>,
}

impl RenderOnce for Progress {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let now = Instant::now();
        let bar = window.use_keyed_state(format!("plugin-progress-{}", self.id), cx, |_, _| Bar {
            since: now, from: self.target.unwrap_or_default(), target: self.target,
        });
        if bar.read(cx).target != self.target {
            bar.update(cx, |bar, cx| {
                bar.retarget(self.target, now);
                cx.notify();
            });
        }
        div().id(format!("progress-{}", self.id)).w_full().when_some(self.label, |row, label| row.aria_label(label)).child(bar)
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
        let curve = |t| timeline::ease(t, [0.2, 0.8, 0.2, 1.0]);
        match self.target {
            Some(to) if reduced || seconds >= 0.45 || self.from == to => (0., to, false),
            Some(to) => (0., self.from + (to - self.from) * curve(seconds / 0.45), true),
            None if reduced => (0.34, 0.32, false),
            None => (0.32 * (-1.1 + 4.3 * curve((seconds / 1.3).fract())), 0.32, true),
        }
    }
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (offset, width, animate) = self.frame(Instant::now(), cx.reduce_motion());
        if animate { window.request_animation_frame(); }
        div().relative().h(px(4.)).w_full().overflow_hidden().rounded(px(2.)).bg(color(theme::TRACK))
            .child(div().absolute().left(relative(offset)).w(relative(width)).h_full()
                .rounded(px(2.)).bg(color(theme::ACCENT)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_target_keeps_current_width_and_stops_frames_at_rest() {
        let now = Instant::now();
        let mut bar = Bar { since: now, from: 0.1, target: Some(0.8) };
        let halfway = now + Duration::from_millis(225);
        let (_, width, moving) = bar.frame(halfway, false);
        assert!(moving && width > 0.45 && width < 0.8);
        bar.retarget(Some(0.96), halfway);
        assert_eq!(bar.frame(halfway, false), (0., width, true));
        assert_eq!(bar.frame(halfway, true), (0., 0.96, false));
        assert_eq!(bar.frame(halfway + Duration::from_millis(451), false), (0., 0.96, false));
        bar.retarget(None, halfway);
        assert!(!bar.frame(halfway, true).2);
        assert!(bar.frame(halfway, false).2);
    }
}
