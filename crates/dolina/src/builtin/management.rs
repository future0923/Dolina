//! The marketplace, MCP and skill management surfaces stay available even
//! when no installable plugin is active.

use crate::{extensions::settings, plugins::settings_pages::Page, settings::SettingsTab};

pub(super) const MARKET: Page = Page { tab: SettingsTab::Plugins, render: settings::plugins_page };
pub(super) const MCP: Page = Page { tab: SettingsTab::Mcp, render: settings::mcp_page };
pub(super) const SKILLS: Page = Page { tab: SettingsTab::Skills, render: settings::skills_page };
