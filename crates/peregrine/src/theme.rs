//! The approved Peregrine palettes and the native component theme.

use std::borrow::Cow;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode};
use gpui_kit::base::{ReduceMotionPreference, set_reduce_motion_preference};
use gpui_kit::{App, Global, WindowAppearance};
use serde::{Deserialize, Serialize};

pub use peregrine_gpui::theme::*;
use peregrine_gpui::theme::apply_mode as change;

// Host-only tones. Native plugins use the shared semantic palette above.
pub const MEMORY_SIDEBAR: Tone = Tone::new(0x1d1d1f, 0xffffff);
pub const USER_BG: Tone = Tone::new(0x3b2d12, 0xfcefd3);
pub const USER_TEXT: Tone = Tone::new(0xfbe9c4, 0x4a3510);
pub const COMPOSER_FOCUSED: Tone = Tone::new(0x3e3e45, 0xc8c8d0);
pub const SEND_DISABLED: Tone = Tone::new(0x3a3a3f, 0xe6e6ea);
pub const SEND_DISABLED_ICON: Tone = Tone::new(0x6a6a72, 0xa5a5ad);
pub const TAB_CLOSE_HOVER: Tone = Tone::new(0x38383e, 0xe3e3e8);
pub const OTHER_SESSION: Tone = Tone::new(0x222225, 0xefeff2);
pub const QUEUE: Tone = Tone::new(0x1c1c1e, 0xf7f7f9);
pub const QUEUE_TRAY: Tone = Tone::new(0x2a2a2d, 0xf4f4f6);
pub const DENY_INK: Tone = Tone::new(0x1d0b0a, 0xffffff);
pub const DOCK_SELECTED: Tone = Tone::new(0x2b2b30, 0xebebef);
pub const DOCK_HOVER: Tone = Tone::new(0x26262a, 0xf2f2f5);
pub const SUGGESTION: Tone = Tone::new(0x1e1e20, 0xfafafb);
pub const COVER_TRACK: Tone = Tone::new(0x34343a, 0xe3e3e8);
pub const MODEL_OPEN: Tone = Tone::new(0x2a2414, 0xfbefd6);
pub const MODEL_OPEN_BORDER: Tone = Tone::new(0x3a3a40, 0xdcdce2);
pub const REVIEW_FILE: Tone = Tone::new(0x1d1d1f, 0xf6f6f8);
pub const REVIEW_FILE_HOVER: Tone = Tone::new(0x212124, 0xefeff2);
pub const FILE_REF_INK: Tone = Tone::new(0xa4caff, 0x215aa8);
pub const FILE_REF_SOURCE: Tone = Tone::new(0x9bacbf, 0x556b87);
pub const FILE_REF_FILL: Tone = Tone::new(0x5b9cf5, 0xeaf2ff);
pub const FILE_REF_BORDER: Tone = Tone::new(0x5b9cf5, 0xd9e6fa);

/// Old names kept for the review panel.
pub const ADDED: Tone = GREEN;
pub const REMOVED: Tone = RED;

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

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Preference { #[default] System, Light, Dark }

impl Preference {
    fn resolve(self, appearance: WindowAppearance) -> ThemeMode {
        match self {
            Self::System => appearance.into(),
            Self::Light => ThemeMode::Light,
            Self::Dark => ThemeMode::Dark,
        }
    }
}

struct Appearance(Preference);
impl Global for Appearance {}

fn path() -> PathBuf { crate::host::data_dir().join("appearance.json") }

fn load(path: &Path) -> Preference {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Preference::System,
        Err(error) => { log::warn!("cannot read appearance preference: {error}"); Preference::System }
    }
}

fn save(path: &Path, preference: impl Serialize) -> std::io::Result<()> {
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(temporary.as_file_mut(), &preference)?;
    temporary.write_all(b"\n")?;
    temporary.persist(path)?;
    Ok(())
}

/// Follow macOS until the user makes an explicit choice with the rail button.
pub fn apply(cx: &mut App) {
    install(load(&path()), cx);
    apply_motion(load_motion(&motion_path()), cx);
}

fn motion_path() -> PathBuf { crate::host::data_dir().join("motion.json") }

fn load_motion(path: &Path) -> bool {
    match std::fs::read(path).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)) {
        Ok(enabled) => enabled,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("cannot read motion preference: {error}");
            }
            true
        }
    }
}

fn apply_motion(enabled: bool, cx: &mut App) {
    let preference = if enabled { ReduceMotionPreference::Allow } else { ReduceMotionPreference::Reduce };
    set_reduce_motion_preference(preference, cx);
}

pub fn set_motion(enabled: bool, cx: &mut App) -> std::io::Result<()> {
    save(&motion_path(), enabled)?;
    apply_motion(enabled, cx);
    Ok(())
}

#[cfg(all(test, feature = "ui-test"))]
pub fn apply_test(cx: &mut App) { install(Preference::Dark, cx); }

fn install(preference: Preference, cx: &mut App) {
    fn config(json: &str) -> Rc<ThemeConfig> {
        Rc::new(serde_json::from_str(json).expect("bundled theme is valid JSON"))
    }
    cx.set_global(Appearance(preference));
    Theme::update(cx, |theme| {
        theme.dark_theme = config(include_str!("../assets/peregrine-theme.json"));
        theme.light_theme = config(include_str!("../assets/peregrine-theme-light.json"));
    });
    change(preference.resolve(cx.window_appearance()), cx);
}

pub fn system_appearance_changed(appearance: WindowAppearance, cx: &mut App) {
    if cx.global::<Appearance>().0 == Preference::System {
        change(appearance.into(), cx);
    }
}

pub fn toggle(cx: &mut App) -> std::io::Result<()> {
    let choice = if is_dark() { Preference::Light } else { Preference::Dark };
    set_preference(choice, cx)
}

pub fn preference(cx: &App) -> Preference { cx.global::<Appearance>().0 }

pub fn set_preference(choice: Preference, cx: &mut App) -> std::io::Result<()> {
    save(&path(), choice)?;
    cx.global_mut::<Appearance>().0 = choice;
    change(choice.resolve(cx.window_appearance()), cx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_defaults_on_and_remembers_either_choice() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("motion.json");
        assert!(load_motion(&path));
        for enabled in [false, true] {
            save(&path, enabled).unwrap();
            assert_eq!(load_motion(&path), enabled);
        }
    }

    #[test]
    fn explicit_choice_survives_restart_and_overrides_system_appearance() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("appearance.json");
        assert!(load(&path).resolve(WindowAppearance::Dark).is_dark());
        save(&path, Preference::Light).unwrap();
        assert!(!load(&path).resolve(WindowAppearance::Dark).is_dark());
        save(&path, Preference::Dark).unwrap();
        assert!(load(&path).resolve(WindowAppearance::Light).is_dark());
        assert_eq!(MAIN.in_mode(false), 0xffffff);
        assert_eq!(MAIN.in_mode(true), 0x161617);
    }
}
