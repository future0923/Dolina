//! Peregrine's dark palette on top of the gpui-component theme.

use std::borrow::Cow;
use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode};
use gpui_kit::{App, Hsla, rgb};

pub const ACCENT: u32 = 0xf2b33d;
pub const STEEL: u32 = 0x8fa3bf;
pub const ADDED: u32 = 0x4cc38a;
pub const REMOVED: u32 = 0xe5534b;
pub const ADDED_BG: u32 = 0x163322;
pub const REMOVED_BG: u32 = 0x3a1b1b;
pub const PANEL: u32 = 0x1b1b1c;
pub const CARD: u32 = 0x19191a;
pub const SUBTLE: u32 = 0x232325;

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
