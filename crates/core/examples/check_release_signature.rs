//! Checks a signed release file the way the portable updater does: `check_package` with the built-in
//! `PUBLIC_KEY`, so a signature made with the release key is proven to pass the program.
//! `cargo run -p writepilot-core --example check_release_signature -- <file> <version>` (the file's `.sig` beside it).
use std::path::Path;

use sha2::{Digest, Sha256};
use writepilot_core::update::{self, Package};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, version] = args.as_slice() else { panic!("usage: check_release_signature <file> <version>") };
    let bytes = std::fs::read(file).expect("the file");
    let package = Package {
        url: format!("https://goldenllama.lol/writepilot/releases/{version}/file"),
        signature: std::fs::read_to_string(format!("{file}.sig")).expect("the .sig beside the file"),
        sha256: Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect(),
        size: bytes.len() as u64,
    };
    match update::check_package(Path::new(file), &package, version, update::PUBLIC_KEY) {
        Ok(()) => println!("SIGNATURE: ok, {file} is signed by the release key for version {version}"),
        Err(e) => {
            println!("SIGNATURE: FAILED: {e}");
            std::process::exit(1);
        }
    }
}
