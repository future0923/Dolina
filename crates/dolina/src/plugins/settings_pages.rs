//! Native management pages are registered independently of runtime parts.
//! A disabled or failed plugin can still expose the page used to inspect it.

use std::path::Path;

use gpui_kit::{AnyElement, Context, IntoElement as _, Window, div};

use crate::{extensions::{self, Library}, settings::SettingsTab, workspace::Workspace};

pub(crate) struct View<'a, 'app> {
    pub data: &'a Path,
    pub state: &'a Library,
    pub viewport: f32,
    pub workspace: &'a Workspace,
    pub window: &'a mut Window,
    pub cx: &'a mut Context<'app, Workspace>,
}

pub(crate) struct Page {
    pub tab: SettingsTab,
    pub render: fn(View<'_, '_>) -> AnyElement,
}

pub(crate) fn render(tab: SettingsTab, viewport: f32, workspace: &Workspace,
    window: &mut Window, cx: &mut Context<Workspace>,
) -> AnyElement {
    let Some(page) = crate::builtin::SETTINGS_PAGES.iter().find(|page| page.tab == tab) else {
        return div().into_any_element();
    };
    let data = extensions::root();
    let state = match Library::load(&data) {
        Ok(state) => state,
        Err(error) => return crate::extensions::settings::load_error(&error),
    };
    (page.render)(View { data: &data, state: &state, viewport, workspace, window, cx })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_extension_tab_has_exactly_one_renderer() {
        let pages = crate::builtin::SETTINGS_PAGES;
        assert_eq!(pages.len(), 6);
        for tab in [SettingsTab::Plugins, SettingsTab::Mcp, SettingsTab::Skills, SettingsTab::Knowledge, SettingsTab::Memory, SettingsTab::Computer] {
            assert_eq!(pages.iter().filter(|page| page.tab == tab).count(), 1);
        }
    }
}
