//! The real actions of the first run: hardware detection, bundle probes and the choice of the engine, downloads over
//! the network.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use writepilot_core::catalog::CatalogModel;
use writepilot_core::download::HttpTransport;
use writepilot_core::fetch::{self, FetchError, FetchEvent, Item, Layout, Retry};
use writepilot_core::firstrun::{Actions, TARGET_P95_MS};
use writepilot_core::hardware::Hardware;
use writepilot_core::setup::{BundleProbe, Decision, SpeedCache, UserChoice};
use writepilot_engine::setup::{self as engine_setup, SPEED_CACHE_FILE, SetupOptions};

/// File name of the engine next to `writepilot.exe`.
pub const ENGINE_EXE: &str = "writepilot-engine.exe";

pub struct AppActions {
    opts: SetupOptions,
    transport: HttpTransport,
    /// The local data directory: every engine start of the first run goes to its `logs/app.log`.
    local: PathBuf,
}

impl AppActions {
    /// `install` is the directory of `writepilot.exe` (the engine and `libs` are there), `local` the local data
    /// directory of the application (models and the speed cache).
    pub fn new(install: &Path, local: &Path) -> AppActions {
        let opts = SetupOptions::new(install.join(ENGINE_EXE), install.join("libs"), local.join("models"), local.join("state"), TARGET_P95_MS);
        AppActions { opts, transport: HttpTransport::new(), local: local.to_path_buf() }
    }

    pub fn libs(&self) -> PathBuf {
        self.opts.libs.clone()
    }

    pub fn models(&self) -> PathBuf {
        self.opts.models.clone()
    }
}

impl Actions for AppActions {
    fn hardware(&mut self) -> Result<Hardware, String> {
        writepilot_engine::hardware::detect()
    }

    fn is_ready(&mut self, item: &Item) -> bool {
        item.is_ready()
    }

    fn disk_free(&mut self, dir: &Path) -> Option<u64> {
        writepilot_engine::hardware::disk_free(dir)
    }

    fn fetch(&mut self, items: &[Item], cancel: &AtomicBool, events: &mut dyn FnMut(FetchEvent)) -> Result<(), FetchError> {
        fetch::fetch(items, &self.transport, cancel, &Retry::default(), events)
    }

    fn probe_bundles(&mut self) -> Result<Vec<BundleProbe>, String> {
        if !self.opts.exe.is_file() {
            return Err(format!("{ENGINE_EXE} is missing next to writepilot.exe ({}): reinstall WritePilot", self.opts.exe.display()));
        }
        // A downloaded CUDA bundle loads only with the Visual C++ runtime next to it. When the copy
        // fails, the probe of the CUDA bundle reports the load error and the engine takes Vulkan or the processor.
        let _ = fetch::complete_vc_runtime(&Layout { libs: self.opts.libs.clone(), models: self.opts.models.clone() });
        let local = &self.local;
        Ok(engine_setup::probe_bundles(&self.opts.exe, &self.opts.libs, self.opts.bundle_timeout, &mut |l| crate::write_log(local, &mut l.log_line())))
    }

    fn choose(&mut self, hw: &Hardware, bundles: &[BundleProbe], models: &[(&'static CatalogModel, PathBuf)], choice: Option<&UserChoice>) -> Result<Decision, String> {
        std::fs::create_dir_all(&self.opts.state).map_err(|e| format!("cannot create {}: {e}", self.opts.state.display()))?;
        let mut opts = self.opts.clone();
        opts.user_choice = choice.cloned();
        let local = &self.local;
        engine_setup::choose(&opts, hw, bundles, models, &mut |l| crate::write_log(local, &mut l.log_line()))
    }

    fn speed_cache(&mut self) -> SpeedCache {
        SpeedCache::load(&self.opts.state.join(SPEED_CACHE_FILE))
    }

    fn unix_now(&mut self) -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }
}
