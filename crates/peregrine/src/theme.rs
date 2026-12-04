//! Peregrine's dark palette on top of the gpui-component theme.

use std::borrow::Cow;
use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode};
use gpui_kit::{App, Hsla, rgb};

pub const MAIN: u32 = 0x161617;
pub const SIDE: u32 = 0x1d1d1f;
pub const RAISED: u32 = 0x232326;
pub const RAISED_2: u32 = 0x2a2a2d;
pub const HOVER: u32 = 0x252528;
pub const LINE: u32 = 0x2e2e33;
pub const LINE_SOFT: u32 = 0x242427;
pub const TEXT: u32 = 0xececee;
pub const TEXT_2: u32 = 0xc9c9ce;
pub const MUTED: u32 = 0x8d8d95;
pub const FAINT: u32 = 0x5d5d65;
pub const ACCENT: u32 = 0xf2b33d;
pub const ACCENT_TEXT: u32 = 0xf6c869;
pub const ACCENT_INK: u32 = 0x1b1405;
pub const SLATE: u32 = 0x8fa3bf;
pub const BLUE: u32 = 0x5b9cf5;
pub const GREEN: u32 = 0x57c78b;
pub const RED: u32 = 0xea6b63;
pub const ORANGE: u32 = 0xf08a4b;
pub const USER_BG: u32 = 0x3b2d12;
pub const USER_TEXT: u32 = 0xfbe9c4;
pub const FIELD: u32 = 0x121213;
pub const MENU: u32 = 0x222225;
pub const PANEL: u32 = 0x19191a;

/// Old names kept for the review panel.
pub const ADDED: u32 = GREEN;
pub const REMOVED: u32 = RED;

/// `hex` with an alpha in 0..=1.
pub fn alpha(hex: u32, alpha: f32) -> Hsla {
    let mut color: Hsla = rgb(hex).into();
    color.a = alpha;
    color
}

pub fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn load_fonts(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf")),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        log::error!("loading bundled fonts failed: {error}");
    }
}

/// Load Peregrine's dark theme. It is registered for both appearances so the
/// window stays dark when the system switches to light mode.
pub fn apply(cx: &mut App) {
    let config: ThemeConfig =
        serde_json::from_str(include_str!("../assets/peregrine-theme.json")).expect("bundled theme is valid JSON");
    let config = Rc::new(config);
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.dark_theme = config.clone();
        theme.light_theme = config.clone();
        theme.apply_config(&config);
    });
}
