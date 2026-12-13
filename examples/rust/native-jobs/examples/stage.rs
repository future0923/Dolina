//! Stage only the reviewed manifest and the sibling binary from this build.
use sha2::{Digest, Sha256};
use std::{env, fs, io, path::PathBuf};

fn main() -> io::Result<()> {
    let out = PathBuf::from(env::args_os().nth(1).expect("new output directory"));
    let binary = env::current_exe()?
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("queue-check");
    let manifest = include_bytes!("../plugin/peregrine-plugin.json");
    fs::create_dir(&out)?;
    fs::create_dir(out.join("bin"))?;
    fs::copy(binary, out.join("bin/queue-check"))?;
    fs::write(out.join("peregrine-plugin.json"), manifest)?;

    // worker::fingerprint visits the sorted tree, including directories.
    // Distribution tar and 'validate' digests use different framing.
    let mut hash = Sha256::new();
    for path in ["bin", "bin/queue-check", "peregrine-plugin.json"] {
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path);
        if path == "bin" {
            hash.update([0]);
        } else {
            let bytes = fs::read(out.join(path))?;
            hash.update([1]);
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
    }
    println!("{:x}", hash.finalize());
    Ok(())
}
