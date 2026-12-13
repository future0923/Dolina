//! Built-in plugins: Peregrine's features, each registered through the
//! plugin kernel. This list is the only place the app names them.

mod computer;
mod features;
mod knowledge;
mod management;
mod memory;
mod voice;

use crate::plugins::Manifest;
use crate::plugins::input_context::Provider;

pub(crate) static ALL: &[&Manifest] = &[
    &knowledge::MANIFEST, &memory::MANIFEST, &computer::MANIFEST, &voice::MANIFEST,
    &features::AUTOMATION_MANIFEST, &features::CHANGES_MANIFEST, &features::HANDOFF_MANIFEST,
];

pub(crate) static INPUT_CONTEXTS: &[Provider] = &[knowledge::INPUT];

pub(crate) static SETTINGS_PAGES: &[crate::plugins::settings_pages::Page] =
    &[management::MARKET, management::MCP, management::SKILLS, knowledge::PAGE, memory::PAGE, computer::PAGE];


#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::ALL;

    #[test]
    fn cards_list_exactly_the_extension_points_each_plugin_registers() {
        for manifest in ALL {
            let listed = manifest
                .card
                .points
                .iter()
                .map(|(key, ..)| *key)
                .collect::<BTreeSet<_>>();
            assert_eq!(
                listed.len(),
                manifest.card.points.len(),
                "{} lists a point twice",
                manifest.id
            );
            assert_eq!(
                listed,
                crate::plugins::registered(manifest).unwrap(),
                "{}",
                manifest.id
            );
        }
    }
}
