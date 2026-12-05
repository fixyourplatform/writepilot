fn main() {
    // The release version and build time the release build sets: a change rebuilds the exe.
    println!("cargo:rerun-if-env-changed=WRITEPILOT_VERSION");
    println!("cargo:rerun-if-env-changed=WRITEPILOT_BUILD_TIME");
    // The icon of the exe and its manifest (per-monitor DPI v2, Common Controls v6, asInvoker).
    println!("cargo:rerun-if-changed=writepilot.rc");
    println!("cargo:rerun-if-changed=writepilot.exe.manifest");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("writepilot.rc", embed_resource::NONE).manifest_required().expect("cannot embed the icon and the manifest");
    }
}
