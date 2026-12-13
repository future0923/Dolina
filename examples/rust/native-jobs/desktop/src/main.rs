//! Only a fingerprint selected by the desktop builder is eligible for native calls.
const APPROVED: &[&str] = &[env!("QUEUE_CHECK_FINGERPRINT")];

fn main() {
    let commands = const { &[native_jobs::registration(APPROVED)] };
    peregrine::run_with_commands(&[], &[], &[], commands);
}
