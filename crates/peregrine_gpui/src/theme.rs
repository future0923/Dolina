//! Colors and drawing helpers shared by Peregrine and its native GPUI plugins.
//! Resolve colors while rendering so open views follow the current appearance.
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{App, Hsla, SharedString, rgb};
use std::cell::Cell;

/// A semantic color's dark and light values. Fixed brand colors can use `u32`.
#[derive(Clone, Copy)]
pub struct Tone(u32, u32);

impl Tone {
    pub const fn new(dark: u32, light: u32) -> Self {
        Self(dark, light)
    }

    pub const fn in_mode(self, dark: bool) -> u32 {
        if dark { self.0 } else { self.1 }
    }
}

impl From<u32> for Tone {
    fn from(hex: u32) -> Self {
        Self(hex, hex)
    }
}

pub const MAIN: Tone = Tone::new(0x161617, 0xffffff);
pub const SIDE: Tone = Tone::new(0x1d1d1f, 0xf5f5f7);
pub const RAISED: Tone = Tone::new(0x232326, 0xffffff);
pub const RAISED_2: Tone = Tone::new(0x2a2a2d, 0xe8e8ec);
pub const HOVER: Tone = Tone::new(0x252528, 0xeeeef1);
pub const LINE: Tone = Tone::new(0x2e2e33, 0xdcdce2);
pub const LINE_SOFT: Tone = Tone::new(0x242427, 0xe8e8ec);
pub const TEXT: Tone = Tone::new(0xececee, 0x1b1b1f);
pub const TEXT_2: Tone = Tone::new(0xc9c9ce, 0x3a3a41);
pub const MUTED: Tone = Tone::new(0x8d8d95, 0x6b6b74);
pub const FAINT: Tone = Tone::new(0x5d5d65, 0x9a9aa3);
pub const ACCENT: Tone = Tone::new(0xf2b33d, 0xf2b33d);
pub const ACCENT_TEXT: Tone = Tone::new(0xf6c869, 0x9a6300);
pub const ACCENT_INK: Tone = Tone::new(0x1b1405, 0x1b1405);
pub const SLATE: Tone = Tone::new(0x8fa3bf, 0x5a6e8b);
pub const BLUE: Tone = Tone::new(0x5b9cf5, 0x2f6fdc);
pub const GREEN: Tone = Tone::new(0x57c78b, 0x1e9a5a);
pub const RED: Tone = Tone::new(0xea6b63, 0xd1453b);
pub const ORANGE: Tone = Tone::new(0xf08a4b, 0xcf6526);
pub const FIELD: Tone = Tone::new(0x121213, 0xf4f4f6);
pub const MENU: Tone = Tone::new(0x222225, 0xffffff);
pub const PANEL: Tone = Tone::new(0x19191a, 0xfbfbfc);
pub const LANE: Tone = Tone::new(0x1a1a1c, 0xf6f6f8);
pub const TRACK: Tone = Tone::new(0x3a3a3f, 0xe3e3e8);
pub const MENU_BORDER: Tone = Tone::new(0x34343a, 0xdcdce2);
pub const MENU_HOVER: Tone = Tone::new(0x2d2d31, 0xf0f0f3);
pub const MENU_RULE: Tone = Tone::new(0x303035, 0xe8e8ec);
pub const DIALOG: Tone = Tone::new(0x1f1f22, 0xffffff);
pub const DIALOG_FIELD: Tone = Tone::new(0x151516, 0xf6f6f8);
pub const BORDER_HOVER: Tone = Tone::new(0x45454c, 0xc4c4cc);
pub const SWITCH_OFF: Tone = Tone::new(0x3a3a40, 0xd4d4db);
pub const SWITCH_KNOB: Tone = Tone::new(0xd8d8dc, 0xffffff);
pub const BADGE_TILE: Tone = Tone::new(0x2c2c31, 0xececf0);

// Color helpers are used during UI rendering (including paint callbacks) on the
// GPUI thread. Update this cache and the component theme as a single operation.
thread_local! { static DARK: Cell<bool> = const { Cell::new(false) }; }

pub fn is_dark() -> bool {
    DARK.get()
}

pub fn shadow(dark: f32, light: f32) -> Hsla {
    alpha(0_u32, if is_dark() { dark } else { light })
}

/// `hex` with an alpha in 0..=1.
pub fn alpha(tone: impl Into<Tone>, alpha: f32) -> Hsla {
    let mut color = color(tone);
    color.a = alpha;
    color
}

pub fn color(tone: impl Into<Tone>) -> Hsla {
    rgb(tone.into().in_mode(is_dark())).into()
}

/// Synchronize the palette and GPUI components on the host UI thread.
/// Applications own this operation. Plugins only need `color` and `alpha`.
#[doc(hidden)]
pub fn apply_mode(mode: ThemeMode, cx: &mut App) {
    DARK.set(mode.is_dark());
    Theme::change(mode, None, cx);
}

/// The host's tinted empty-state backdrop, available from its asset source.
pub const PLUGIN_EMPTY_GLOW: &str = "icons/plugin-empty-glow.svg";

/// Monospace font of the active GPUI theme.
pub fn mono(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

/// Evaluate a CSS cubic-bezier easing curve at elapsed time `t` in 0..=1.
/// Callers choose whether to animate according to the user's motion preference.
pub fn ease(t: f32, [x1, y1, x2, y2]: [f32; 4]) -> f32 {
    if t <= 0. || t >= 1. {
        return t;
    }
    let bezier =
        |u: f32, a, b| 3. * (1. - u).powi(2) * u * a + 3. * (1. - u) * u.powi(2) * b + u.powi(3);
    let (mut lo, mut hi) = (0., 1.);
    for _ in 0..12 {
        let u = (lo + hi) * 0.5;
        if bezier(u, x1, x2) < t {
            lo = u;
        } else {
            hi = u;
        }
    }
    bezier((lo + hi) * 0.5, y1, y2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_colors_and_opacity_follow_appearance() {
        DARK.set(false);
        assert_eq!(color(MAIN), Hsla::from(rgb(0xffffff)));
        assert_eq!(color(ACCENT_TEXT), Hsla::from(rgb(0x9a6300)));
        DARK.set(true);
        assert_eq!(color(MAIN), Hsla::from(rgb(0x161617)));
        let mut label = color(ACCENT_TEXT);
        assert_eq!(label, Hsla::from(rgb(0xf6c869)));
        label.a = 0.35;
        assert_eq!(alpha(ACCENT_TEXT, 0.35), label);
        DARK.set(false);
    }

    #[test]
    fn cubic_bezier_tracks_time_and_reaches_endpoints() {
        let curve = [0.25, 0.1, 0.25, 1.0];
        assert_eq!(ease(0., curve), 0.);
        assert_eq!(ease(1., curve), 1.);
        assert!((ease(0.5, curve) - 0.8024).abs() < 0.0005);
    }
}
