//! Prepares the llama.cpp libraries that the installer carries: downloads the CPU and Vulkan archives
//! by the addresses and sha256 of the catalog and unpacks them with the code the application uses, so each directory
//! carries the marker that `bundle::is_extracted` accepts and the first run does not download them again.
//!
//!     cargo run --release --locked -p writepilot-core --example prepare_libs -- <libs directory>
//!
//! Bundles already unpacked there (marker with the catalog sha256) are kept without the network. CUDA is not
//! prepared: it is downloaded on the user's computer when the hardware needs it.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use writepilot_core::bundle;
use writepilot_core::catalog::{BundleKind, library_bundle};
use writepilot_core::download::HttpTransport;
use writepilot_core::fetch::{self, FetchEvent, Item, Layout, Retry};

fn main() -> ExitCode {
    let Some(libs) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: prepare_libs <libs directory>");
        return ExitCode::from(2);
    };
    let layout = Layout { libs: libs.clone(), models: libs.join("_unused") };
    let bundles = [library_bundle(BundleKind::Cpu), library_bundle(BundleKind::Vulkan)];
    let items: Vec<Item> = bundles.iter().map(|b| Item::bundle(&layout, b)).collect();
    let mut last_tenth = u64::MAX;
    let result = fetch::fetch(&items, &HttpTransport::new(), &AtomicBool::new(false), &Retry::default(), &mut |e| match e {
        FetchEvent::Progress { item, all_received, all_total, .. } => {
            let percent = all_received * 100 / all_total.max(1);
            if percent / 10 != last_tenth {
                last_tenth = percent / 10;
                println!("{item}: {percent}%");
            }
        }
        other => println!("{other:?}"),
    });
    if let Err(e) = result {
        eprintln!("prepare_libs: {e}");
        return ExitCode::FAILURE;
    }
    // The download directory keeps only the downloader's lock files now; the installer must not carry it.
    match std::fs::remove_dir_all(libs.join("_archives")) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!("prepare_libs: cannot remove {}: {e}", libs.join("_archives").display());
            return ExitCode::FAILURE;
        }
    }
    for b in bundles {
        let dir = layout.bundle_dir(b);
        if !bundle::is_extracted(&dir, b.sha256) {
            eprintln!("prepare_libs: {} has no marker of {} after unpacking", dir.display(), b.file);
            return ExitCode::FAILURE;
        }
        println!("ready: {} ({})", dir.display(), b.file);
    }
    ExitCode::SUCCESS
}
