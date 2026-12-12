//! Stands in for Peregrine's `--plugin-sandbox` mode in this crate's tests.
fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(peregrine_sandbox::FLAG) { std::process::exit(2); }
    let rules = args.next().unwrap_or_default();
    std::process::exit(peregrine_sandbox::run(&rules));
}
