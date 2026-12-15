//! Native layouts for task sources. Register once, before starting the desktop.
//! The host owns navigation, focus, live inputs, auth, and write confirmation.
//! A layout receives display data plus host-wired controls for the current frame.
use crate::{gpui::AnyElement, sdk::tasks::Registration};
use std::sync::OnceLock;

pub struct Contribution {
    pub adapter: Registration,
    pub layout: &'static dyn Layout,
}

static LAYOUTS: OnceLock<&'static [Contribution]> = OnceLock::new();

/// An adapter must also be registered separately with the host. Installing a
/// layout alone never authorizes it to handle a source or its credentials.
pub fn install(layouts: &'static [Contribution]) {
    assert!(
        LAYOUTS.set(layouts).is_ok(),
        "task layouts already registered"
    );
}

/// Resolve only after the host has approved the installed source. Missing,
/// ambiguous and stale layouts all fall back to the standard task template.
pub fn find(plugin: &str, source: &str, binding: &str) -> Option<&'static dyn Layout> {
    select(
        LAYOUTS.get().copied().unwrap_or_default(),
        plugin,
        source,
        binding,
    )
}

fn select(
    layouts: &[Contribution],
    plugin: &str,
    source: &str,
    binding: &str,
) -> Option<&'static dyn Layout> {
    let mut entries = layouts
        .iter()
        .filter(|e| e.adapter.plugin == plugin && e.adapter.source == source);
    let entry = entries.next()?;
    let (revision, rest) = binding.split_once(':')?;
    let (digest, _) = rest.split_once(':')?;
    (entries.next().is_none()
        && revision == entry.adapter.revision
        && entry.adapter.fingerprints.contains(&digest))
    .then_some(entry.layout)
}

pub trait Layout: Sync {
    /// Surface behind list, details and the host connection form.
    fn surface(&self) -> crate::gpui::Hsla;
    fn header(&self, header: Header<'_>) -> AnyElement;
    /// Presentation only. The default text comes from the reviewed manifest.
    fn field_placeholder(&self, _id: &str, default: String) -> String {
        default
    }
    fn field_help(&self, _id: &str, default: String) -> String {
        default
    }
    fn connection(&self, form: Connection<'_>) -> FormLayout;
    fn columns(&self, columns: Columns) -> AnyElement;
    fn row(&self, entry: Entry<'_>) -> Vec<AnyElement>;
    fn detail(&self, detail: Detail<'_>) -> Vec<AnyElement>;
}

pub struct Header<'a> {
    pub plugin: &'a str,
    pub title: &'a str,
    pub shared: bool,
    pub writable: bool,
    pub connected: bool,
    pub offline: bool,
    /// Host-rendered account/site or project status.
    pub subtitle: AnyElement,
    pub actions: Vec<AnyElement>,
}

/// Deliberately excludes field values and input elements.
pub struct Connection<'a> {
    pub title: &'a str,
    pub editing: bool,
    pub keychain: bool,
    pub field_ids: &'a [&'a str],
}

pub struct FormLayout {
    pub intro: Vec<AnyElement>,
    /// The host appends unmentioned fields in declaration order. Repeated or
    /// unknown ids cannot remove, duplicate or substitute an input.
    pub order: Vec<String>,
}

pub struct Columns {
    pub width: f32,
    pub narrow: bool,
    pub showing_detail: bool,
    pub list: AnyElement,
    pub detail: AnyElement,
}

pub struct Entry<'a> {
    pub id: &'a str,
    pub kind: &'a str,
    pub kind_label: &'a str,
    pub title: &'a str,
    pub status: &'a str,
    pub severity: &'a str,
    pub updated: &'a str,
    /// Set only when an explicit lookup is absent from the cached inbox.
    pub outside_inbox: bool,
    pub mono: crate::gpui::SharedString,
}

pub struct Detail<'a> {
    pub entry: Entry<'a>,
    /// Inner page width after the host's responsive padding.
    pub width: f32,
    pub narrow: bool,
    pub in_project: bool,
    pub cached: bool,
    pub actions: AnyElement,
    pub fields: &'a [(String, String)],
    pub sections: &'a [(String, String)],
    pub history: &'a [String],
    pub screenshots: Option<Screenshots<'a>>,
}

/// The host fetches and previews the images. No site URL or cookie is needed.
pub struct Screenshots<'a> {
    pub provider: &'a str,
    pub count: usize,
    pub missing: bool,
    pub loading: Option<AnyElement>,
    pub thumbnails: Vec<AnyElement>,
}
