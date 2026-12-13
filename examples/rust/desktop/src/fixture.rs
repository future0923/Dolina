//! Exercise both real example modules inside the host's GPUI test context.
#[path = "../../native-project/src/lib.rs"]
mod directories;
#[path = "../../native-summary/src/lib.rs"]
mod summary;
use peregrine_gpui::Registration;

pub static PLUGINS: &[Registration] = &[
    Registration::from_pages(&directories::PLUGIN),
    Registration::from_pages(&summary::PLUGIN),
];
