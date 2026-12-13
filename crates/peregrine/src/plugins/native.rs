//! Native plugins are linked at build time, enabled through the normal plugin kernel.
use super::{Card, Manifest, Switch, Tint};
use peregrine_gpui::{Page, Plugin, Registration};
use peregrine_plugin_api::ui::{Surface, View};
use peregrine_plugin_sdk::{Lifetime, valid_id};
use std::{
    collections::{BTreeSet, HashMap},
    sync::OnceLock,
};

struct Linked {
    plugin: &'static Plugin,
    manifest: Manifest,
}

static LINKED: OnceLock<Vec<Linked>> = OnceLock::new();

pub(crate) fn manifests() -> impl Iterator<Item = &'static Manifest> {
    LINKED
        .get()
        .into_iter()
        .flatten()
        .map(|item| &item.manifest)
}

pub(crate) fn check_install(id: &str) -> Result<(), String> {
    if manifests().any(|manifest| manifest.id == id) {
        return Err(format!("原生插件已使用标识 {id}，不能由安装包覆盖"));
    }
    Ok(())
}

fn check_pages(reg: &Registration) -> Result<(), String> {
    let plugin = reg.plugin;
    if !super::manifest::namespace_id(plugin.id)
        || reg.core.id != plugin.id
        || plugin.name.trim().is_empty()
        || plugin.pages.is_empty()
    {
        return Err("页面插件声明不完整或标识不一致".into());
    }
    let mut ids = BTreeSet::new();
    for page in plugin.pages {
        if !valid_id(page.id) || !ids.insert(page.id) || page.title.trim().is_empty() {
            return Err(format!("页面标识无效、重复或标题为空 {}", page.id));
        }
    }
    Ok(())
}

pub(crate) fn install(registrations: &'static [Registration]) {
    if registrations.is_empty() {
        return;
    }
    let installed = match crate::extensions::Library::load(&crate::extensions::root()) {
        Ok(library) => library.plugins,
        Err(error) => {
            eprintln!("无法核对已安装插件，跳过原生扩展: {error}");
            return;
        }
    };
    let reserved: Vec<_> = crate::builtin::ALL
        .iter()
        .map(|m| m.id)
        .chain(installed.iter().map(|p| p.id.as_str()))
        .collect();
    let services: Vec<_> = super::CORE
        .iter()
        .copied()
        .chain(
            crate::builtin::ALL
                .iter()
                .flat_map(|m| m.provides.iter().copied()),
        )
        .collect();
    let inputs: Vec<_> = registrations
        .iter()
        .map(|r| (r.core, check_pages(r)))
        .collect();
    let results = peregrine_plugin_sdk::validate(&inputs, &reserved, &services);
    let linked = registrations
        .iter()
        .zip(results)
        .filter_map(|(reg, result)| {
            if let Err(error) = result {
                eprintln!("跳过原生插件 {}: {error}", reg.plugin.id);
                return None;
            }
            Some(Linked {
                plugin: reg.plugin,
                manifest: manifest(reg),
            })
        })
        .collect();
    assert!(
        LINKED.set(linked).is_ok(),
        "native registry already installed"
    );
}

fn manifest(reg: &Registration) -> Manifest {
    let plugin = reg.plugin;
    Manifest {
        id: plugin.id,
        name: plugin.name,
        api: "^1",
        requires: reg.core.requires,
        provides: reg.core.provides,
        apply: |ctx| {
            ctx.hosts(&["pages"]);
            Ok(())
        },
        card: Card {
            icon: plugin.icon,
            tint: Tint::Slate,
            about: plugin.about,
            off_about: None,
            points: &[("pages", "侧栏页面", "原生 GPUI 页面")],
            switch: Switch::Plugin,
            settings: None,
            check: None,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub lifetime: Lifetime,
    pub plugin: &'static str,
    pub name: &'static str,
    pub view: View,
    pub icon: gpui_kit::assets::IconName,
}

impl Target {
    /// Rendering checks only the lifetime of the published entry.
    pub fn page(&self) -> Option<&'static Page> {
        if !self.lifetime.is_current() {
            return None;
        }
        let plugin = LINKED
            .get()?
            .iter()
            .find(|item| item.plugin.id == self.plugin)?
            .plugin;
        plugin.pages.iter().find(|p| p.id == self.view.id)
    }

    /// A click can arrive after another process toggled this plugin. Refresh
    /// before checking whether the target still belongs to this generation.
    pub fn page_for_mount(&self) -> Option<&'static Page> {
        if !super::is_active(&crate::extensions::root(), self.plugin) {
            return None;
        }
        self.page()
    }
}

pub(crate) fn available() -> impl Iterator<Item = Target> {
    if LINKED.get().is_none_or(Vec::is_empty) {
        return Vec::new().into_iter();
    }
    super::cached_native_pages(&crate::extensions::root()).into_iter()
}

pub(super) fn targets(runtime: &super::Runtime) -> Vec<Target> {
    let Some(linked) = LINKED.get().filter(|items| !items.is_empty()) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    let active: HashMap<_, _> = runtime.active().map(|(m, parts)| (m.id, parts)).collect();
    for item in linked {
        let p = item.plugin;
        let Some(parts) = active.get(p.id) else {
            continue;
        };
        targets.extend(p.pages.iter().map(|page| Target {
            lifetime: parts.lifetime.lifetime(),
            plugin: p.id,
            name: p.name,
            icon: p.icon,
            view: View {
                id: page.id.into(),
                title: page.title.into(),
                surface: Surface::SidebarPage,
                task_source: None,
                task_mcp: None,
                task_connection: None,
                task: None,
            },
        }));
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_local_ids_reject_the_whole_plugin_without_mounting() {
        const PAGE: Page = Page {
            id: "same",
            title: "Example",
            mount: |_, _, _| panic!("must not mount while validating"),
        };
        static BAD: Plugin = Plugin {
            id: "example.duplicate",
            name: "Example",
            about: "",
            icon: gpui_kit::assets::IconName::Folder,
            pages: &[PAGE, PAGE],
        };
        assert!(check_pages(&Registration::from_pages(&BAD)).is_err());
    }
}
