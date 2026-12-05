//! Hand-written declarations of the part of the llama.cpp C API the engine uses, taken from `include/llama.h` and
//! `ggml/include/ggml-backend.h` of release b12110 (= stable v0.9.0, commit cd959bae). The libraries
//! are loaded at run time from one directory chosen by the caller: exactly one bundle per process, dependencies
//! looked up only in that directory, the `cudart`
//! directory and the system directory, so a same-named DLL can never come from another bundle or from PATH.
//! Struct layouts must match that header exactly; `Api::load` checks the documented defaults to catch a mismatch.

use std::ffi::{CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    AddDllDirectory, GetProcAddress, LOAD_LIBRARY_FLAGS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
    LOAD_LIBRARY_SEARCH_USER_DIRS, LoadLibraryExW, SetDefaultDllDirectories,
};
use windows::core::{HSTRING, PCSTR};

pub type Token = i32;
pub type Pos = i32;
pub type SeqId = i32;

#[repr(C)]
pub struct Opaque {
    _private: [u8; 0],
}
pub type Model = Opaque;
pub type Context = Opaque;
pub type Vocab = Opaque;
pub type Memory = *mut Opaque;
pub type Device = *mut Opaque;
pub type Registry = *mut Opaque;

pub type AbortCallback = Option<unsafe extern "C" fn(data: *mut c_void) -> bool>;
pub type LogCallback = Option<unsafe extern "C" fn(level: i32, text: *const c_char, user_data: *mut c_void)>;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ModelParams {
    pub devices: *mut Device,
    pub tensor_buft_overrides: *const c_void,
    pub n_gpu_layers: i32,
    pub split_mode: i32,
    pub load_mode: i32,
    pub lazy_mode: i32,
    pub main_gpu: i32,
    pub tensor_split: *const f32,
    pub progress_callback: *const c_void,
    pub progress_callback_user_data: *mut c_void,
    pub kv_overrides: *const c_void,
    pub vocab_only: bool,
    pub check_tensors: bool,
    pub use_extra_bufts: bool,
    pub no_host: bool,
    pub no_alloc: bool,
    pub load_mtp: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ContextParams {
    pub n_ctx: u32,
    pub n_batch: u32,
    pub n_ubatch: u32,
    pub n_seq_max: u32,
    pub n_rs_seq: u32,
    pub n_outputs_max: u32,
    pub n_outputs_max_per_seq: u32,
    pub n_threads: i32,
    pub n_threads_batch: i32,
    pub ctx_type: i32,
    pub rope_scaling_type: i32,
    pub pooling_type: i32,
    pub attention_type: i32,
    pub flash_attn_type: i32,
    pub rope_freq_base: f32,
    pub rope_freq_scale: f32,
    pub yarn_ext_factor: f32,
    pub yarn_attn_factor: f32,
    pub yarn_beta_fast: f32,
    pub yarn_beta_slow: f32,
    pub yarn_orig_ctx: u32,
    pub defrag_thold: f32,
    pub cb_eval: *const c_void,
    pub cb_eval_user_data: *mut c_void,
    pub type_k: i32,
    pub type_v: i32,
    pub moe_cache_size: usize,
    pub abort_callback: AbortCallback,
    pub abort_callback_data: *mut c_void,
    pub embeddings: bool,
    pub offload_kqv: bool,
    pub no_perf: bool,
    pub op_offload: bool,
    pub swa_full: bool,
    pub kv_unified: bool,
    pub samplers: *mut c_void,
    pub n_samplers: usize,
    pub ctx_other: *mut Context,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Batch {
    pub n_tokens: i32,
    pub token: *mut Token,
    pub embd: *mut f32,
    pub pos: *mut Pos,
    pub n_seq_id: *mut i32,
    pub seq_id: *mut *mut SeqId,
    pub logits: *mut i8,
}

pub const DEVICE_TYPE_CPU: i32 = 0;
pub const DEVICE_TYPE_GPU: i32 = 1;
pub const DEVICE_TYPE_IGPU: i32 = 2;

macro_rules! api {
    ($($name:ident : fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// Function pointers resolved from llama.dll / ggml.dll / ggml-base.dll of one release directory.
        #[allow(non_snake_case)]
        pub struct Api {
            modules: Vec<HMODULE>,
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            fn resolve(modules: Vec<HMODULE>) -> Result<Api, String> {
                $(
                    let $name = {
                        let sym = CString::new(stringify!($name)).unwrap();
                        let found = modules.iter().find_map(|m| {
                            // SAFETY: valid module handle and NUL-terminated name.
                            unsafe { GetProcAddress(*m, PCSTR(sym.as_ptr() as *const u8)) }
                        });
                        let f = found.ok_or_else(|| format!("symbol {} not found", stringify!($name)))?;
                        // SAFETY: the signature is copied from the b12110 header for this exported symbol.
                        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(f) }
                    };
                )*
                Ok(Api { modules, $($name,)* })
            }
        }
    };
}

api! {
    llama_backend_init: fn();
    llama_log_set: fn(LogCallback, *mut c_void);
    llama_print_system_info: fn() -> *const c_char;
    llama_model_default_params: fn() -> ModelParams;
    llama_context_default_params: fn() -> ContextParams;
    llama_model_load_from_file: fn(*const c_char, ModelParams) -> *mut Model;
    llama_model_free: fn(*mut Model);
    llama_init_from_model: fn(*mut Model, ContextParams) -> *mut Context;
    llama_free: fn(*mut Context);
    llama_model_get_vocab: fn(*const Model) -> *const Vocab;
    llama_model_desc: fn(*const Model, *mut c_char, usize) -> i32;
    llama_model_size: fn(*const Model) -> u64;
    llama_model_n_swa: fn(*const Model) -> i32;
    llama_model_chat_template: fn(*const Model, *const c_char) -> *const c_char;
    llama_n_ctx: fn(*const Context) -> u32;
    llama_vocab_n_tokens: fn(*const Vocab) -> i32;
    llama_vocab_is_eog: fn(*const Vocab, Token) -> bool;
    llama_vocab_get_add_bos: fn(*const Vocab) -> bool;
    llama_vocab_get_attr: fn(*const Vocab, Token) -> u32;
    llama_tokenize: fn(*const Vocab, *const c_char, i32, *mut Token, i32, bool, bool) -> i32;
    llama_token_to_piece: fn(*const Vocab, Token, *mut c_char, i32, i32, bool) -> i32;
    llama_batch_init: fn(i32, i32, i32) -> Batch;
    llama_batch_free: fn(Batch);
    llama_decode: fn(*mut Context, Batch) -> i32;
    llama_get_logits_ith: fn(*mut Context, i32) -> *mut f32;
    llama_get_memory: fn(*const Context) -> Memory;
    llama_memory_clear: fn(Memory, bool);
    llama_memory_seq_rm: fn(Memory, SeqId, Pos, Pos) -> bool;
    llama_memory_seq_cp: fn(Memory, SeqId, SeqId, Pos, Pos);
    llama_memory_seq_pos_min: fn(Memory, SeqId) -> Pos;
    llama_memory_seq_pos_max: fn(Memory, SeqId) -> Pos;
    llama_set_abort_callback: fn(*mut Context, AbortCallback, *mut c_void);
    llama_synchronize: fn(*mut Context);
    ggml_backend_load_all_from_path: fn(*const c_char);
    ggml_backend_reg_count: fn() -> usize;
    ggml_backend_reg_get: fn(usize) -> Registry;
    ggml_backend_reg_name: fn(Registry) -> *const c_char;
    ggml_backend_dev_count: fn() -> usize;
    ggml_backend_dev_get: fn(usize) -> Device;
    ggml_backend_dev_name: fn(Device) -> *const c_char;
    ggml_backend_dev_description: fn(Device) -> *const c_char;
    ggml_backend_dev_type: fn(Device) -> i32;
    ggml_backend_dev_memory: fn(Device, *mut usize, *mut usize);
}

/// Where dependencies of a loaded DLL are looked up: its own directory, the directories added with
/// `AddDllDirectory` (the bundle and `cudart`) and System32. Not the executable's directory, not the current
/// directory, not PATH.
const SEARCH: LOAD_LIBRARY_FLAGS =
    LOAD_LIBRARY_FLAGS(LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR.0 | LOAD_LIBRARY_SEARCH_USER_DIRS.0 | LOAD_LIBRARY_SEARCH_SYSTEM32.0);

fn load_module(path: &Path) -> Result<HMODULE, String> {
    // SAFETY: loading a DLL by absolute path with an explicit search set for its dependencies.
    unsafe { LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, SEARCH) }.map_err(|e| format!("LoadLibraryExW({}): {e}", path.display()))
}

/// Restricts the DLL search of the whole process (also the plain `LoadLibraryW` calls ggml makes for its backend
/// DLLs) to the added directories and System32, then adds `dirs`.
fn restrict_search(dirs: &[&Path]) -> Result<(), String> {
    // SAFETY: process-wide loader setting with documented flags; called before any llama.cpp library is loaded.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_FLAGS(LOAD_LIBRARY_SEARCH_USER_DIRS.0 | LOAD_LIBRARY_SEARCH_SYSTEM32.0)) }
        .map_err(|e| format!("SetDefaultDllDirectories: {e}"))?;
    for d in dirs {
        let abs = std::path::absolute(d).map_err(|e| format!("{}: {e}", d.display()))?;
        // SAFETY: NUL-terminated absolute path; the returned cookie is kept for the life of the process.
        let cookie = unsafe { AddDllDirectory(&HSTRING::from(abs.as_os_str())) };
        if cookie.is_null() {
            return Err(format!("AddDllDirectory({}): {}", abs.display(), windows::core::Error::from_thread()));
        }
    }
    Ok(())
}

/// Tries to load a DLL and unloads it again; returns the Windows error text if it cannot be loaded.
/// Used to explain why ggml silently skipped a backend (ggml's own loader is silent in release builds).
pub fn try_load(path: &Path) -> Result<(), String> {
    let m = load_module(path)?;
    // SAFETY: handle returned by LoadLibraryExW just above.
    unsafe { FreeLibrary(m) }.map_err(|e| e.to_string())
}

pub fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: llama.cpp returns NUL-terminated strings that live as long as the library.
    unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// The bundle loaded in this process: its directories and the resolved functions, alive until the process ends.
static BUNDLE: Mutex<Option<(PathBuf, Option<PathBuf>, &'static Api)>> = Mutex::new(None);

/// Loads the llama.cpp bundle from `lib_dir` (with `cudart_dir` for the CUDA runtime) once per process and registers
/// every backend DLL of that directory with ggml. A second call with the same directories returns the same bundle; a
/// call with other directories is refused: two bundles in one process could resolve a dependency from each other.
pub fn bundle(lib_dir: &Path, cudart_dir: Option<&Path>, log: LogCallback) -> Result<&'static Api, String> {
    let mut guard = BUNDLE.lock().map_err(|_| "llama.cpp bundle lock poisoned".to_string())?;
    if let Some((dir, cudart, api)) = guard.as_ref() {
        if dir.as_path() == lib_dir && cudart.as_deref() == cudart_dir {
            return Ok(api);
        }
        return Err(format!(
            "one llama.cpp bundle per process: {} is already loaded, {} was requested",
            dir.display(),
            lib_dir.display()
        ));
    }
    let mut dirs = vec![lib_dir];
    dirs.extend(cudart_dir);
    restrict_search(&dirs)?;
    let api: &'static Api = Box::leak(Box::new(Api::load(lib_dir)?));
    let dir = CString::new(lib_dir.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: valid callback with the ggml_log_callback signature (or none); NUL-terminated directory path.
    unsafe {
        (api.llama_log_set)(log, std::ptr::null_mut());
        (api.llama_backend_init)();
        (api.ggml_backend_load_all_from_path)(dir.as_ptr());
    }
    *guard = Some((lib_dir.to_path_buf(), cudart_dir.map(Path::to_path_buf), api));
    Ok(api)
}

impl Api {
    /// Loads llama.dll and its ggml libraries from `dir` and checks the struct layouts against known defaults.
    fn load(dir: &Path) -> Result<Api, String> {
        let mut modules = Vec::new();
        for name in ["ggml-base.dll", "ggml.dll", "llama.dll"] {
            modules.push(load_module(&dir.join(name))?);
        }
        let api = Api::resolve(modules)?;
        // SAFETY: plain calls without arguments returning structs by value.
        let (m, c) = unsafe { ((api.llama_model_default_params)(), (api.llama_context_default_params)()) };
        let ok = m.n_gpu_layers == -1
            && m.split_mode == 1
            && m.load_mode == -1
            && m.lazy_mode == 1
            && m.use_extra_bufts
            && !m.load_mtp
            && c.n_ctx == 512
            && c.n_batch == 2048
            && c.n_ubatch == 512
            && c.n_outputs_max_per_seq == 1
            && c.flash_attn_type == -1
            && c.yarn_beta_slow == -1.0
            && c.defrag_thold == -1.0
            && c.type_k == 1
            && c.moe_cache_size == 0
            && c.offload_kqv
            && c.no_perf
            && c.swa_full
            && !c.kv_unified
            && c.n_samplers == 0
            && c.ctx_other.is_null();
        if !ok {
            return Err(format!(
                "{}: llama.dll defaults do not match the b12110 header, the struct layout differs: this is not the llama.cpp release the engine was built for",
                dir.display()
            ));
        }
        Ok(api)
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }
}

// SAFETY: Api holds module handles that stay loaded for the life of the process (the bundle is leaked) and plain
// function pointers; llama.cpp itself is used from one thread at a time by the engine.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}
