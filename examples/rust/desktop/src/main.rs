//! All trusted plugins in this distribution are declared here.
use peregrine_gpui::Registration;

static PLUGINS: &[Registration] = &[
    Registration::from_pages(&native_project::PLUGIN),
    #[cfg(feature = "pair")]
    Registration::from_pages(&native_summary::PLUGIN),
];

fn main() {
    peregrine::run(PLUGINS);
}
