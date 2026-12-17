//! Source API for trusted GPUI extensions. The desktop loader requires an
//! exact runtime match. This is not a stable Rust ABI across SDK builds.
pub mod desktop;
pub use sdk::project::Project;
use std::sync::Arc;

use gpui::{AnyView, App, Hsla, Window, assets::IconName};
pub use gpui_kit as gpui;

pub struct Plugin {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    pub icon: IconName,
    pub pages: &'static [Page],
}

pub struct Page {
    pub id: &'static str,
    pub title: &'static str,
    pub mount: fn(Host, &mut Window, &mut App) -> AnyView,
}

pub struct Host {
    pub menu: menu::Menu,
    /// Invalidated on close, project change or plugin deactivation.
    pub lifetime: sdk::Lifetime,
    /// Snapshot of the focused conversation's project. No project in a global chat.
    pub project: Option<Project>,
    /// Read access is scoped to this mount. Clone these handles for async work.
    pub projects: Arc<dyn sdk::project::Projects>,
    pub git: Arc<dyn sdk::project::Git>,
    pub storage: sdk::storage::Storage,
    pub references: sdk::references::References,
    /// Resolve on each render so an open page follows changes to the host theme.
    pub palette: fn() -> Palette,
}

pub struct Palette {
    pub text: Hsla,
    pub muted: Hsla,
    pub line: Hsla,
    pub surface: Hsla,
    pub hover: Hsla,
    pub accent_text: Hsla,
}

pub use dolina_plugin_sdk as sdk;

/// A distribution may supply service dependencies without changing page literals.
pub struct Registration {
    pub plugin: &'static Plugin,
    pub core: sdk::CoreRegistration,
}

impl Registration {
    pub const fn from_pages(plugin: &'static Plugin) -> Self {
        Self {
            plugin,
            core: sdk::CoreRegistration::pages(plugin.id),
        }
    }
}

pub mod theme;

pub mod menu;
pub mod running_feedback;
pub mod plugin_progress;
pub mod surface;
pub mod read_recovery;

pub mod task;
