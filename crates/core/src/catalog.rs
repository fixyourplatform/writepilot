//! Model catalog and llama.cpp library bundles.
//!
//! Every address, size and sha256 here is real: the first four models and the libraries were
//! downloaded and verified with the engine, the other models from the Hugging Face API
//! (`/api/models/<repo>/tree/main`: `size` and the LFS `oid`, which is the sha256 of the file), checked
//! 2026-11-12 (the two senior mixture-of-experts models: ggml-org Q4 files, served without signing in). Memory figures are measurements on real machines;
//! where nothing was measured, the value is [`Measured::NotMeasured`], never a guess.
//! The models of the second part of the list are fixed by repository, file and size in bytes, the
//! sha256 from the Hugging Face API, checked 2026-11-14; see [`Origin`].

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// How a typing suggestion request is fed to the model (`--format` of the engine probe).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PromptFormat {
    /// Instruct models: a user turn asking to continue, the model turn starts with the typed text.
    Turn,
    /// Base models: the text as is.
    Raw,
}

/// A memory figure that is either measured by the probe or explicitly not measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Measured {
    /// Mebibytes (2^20 bytes), as the probe reports them.
    Mib(u32),
    NotMeasured,
}

impl Measured {
    pub fn bytes(self) -> Option<u64> {
        match self {
            Measured::Mib(m) => Some(u64::from(m) << 20),
            Measured::NotMeasured => None,
        }
    }
}

/// Memory taken by a model with one context, as measured by the probe on a machine with an RTX 5080.
///
/// The process working set includes more than the weights: on a GPU, llama.cpp keeps the per-layer embedding table
/// of Gemma 4 in system memory, so the RAM figure on the GPU is about 2 GB for Gemma 4 E2B.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MemoryFootprint {
    /// Peak process working set with the model on the GPU (CUDA run).
    pub gpu_ram: Measured,
    /// Video memory taken on the GPU (drop of free device memory from before load to after warmup, CUDA run).
    pub gpu_vram: Measured,
    /// Peak process working set with the model on the processor.
    pub cpu_ram: Measured,
}

/// Size class of a model in the list: light, medium and senior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelGroup {
    Light,
    Medium,
    Senior,
}

/// Where a catalog entry's file comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Origin {
    /// The first part of the list (instruct models, `ggml-org` and the authors' files).
    Ours,
    /// A file of the second part of the list (mostly base models): its Hugging Face repository, file and size to the
    /// byte are fixed by a test.
    Listed,
    /// A model with no public file of its own in the quantization we want: the nearest public file of the same weights
    /// (base, not instruct) and quantization stands in for it.
    StandIn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CatalogModel {
    pub id: &'static str,
    pub name: &'static str,
    pub group: ModelGroup,
    pub hf_repo: &'static str,
    pub hf_file: &'static str,
    pub size_bytes: u64,
    /// Lowercase hex sha256 of the whole file.
    pub sha256: &'static str,
    pub prompt_format: PromptFormat,
    pub origin: Origin,
    pub memory: MemoryFootprint,
}

impl CatalogModel {
    pub fn url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/main/{}", self.hf_repo, self.hf_file)
    }
}

const NOT_MEASURED: MemoryFootprint = MemoryFootprint {
    gpu_ram: Measured::NotMeasured,
    gpu_vram: Measured::NotMeasured,
    cpu_ram: Measured::NotMeasured,
};

/// The catalog, in no particular order (the choice orders candidates itself).
pub const MODELS: &[CatalogModel] = &[
    CatalogModel {
        id: "gemma-4-e2b",
        name: "Gemma 4 Instruct E2B",
        group: ModelGroup::Light,
        hf_repo: "ggml-org/gemma-4-E2B-it-GGUF",
        hf_file: "gemma-4-E2B-it-Q4_0.gguf",
        size_bytes: 2_841_481_184,
        sha256: "8e30dff3ac4c8434c49a7036fa15564bdbb6044e42bf04550bf1a096ad7e6a52",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        // typing-e2b-it-turn-cuda-v2.json: peak working set 2126.6 MiB, VRAM 2210 MiB;
        // typing-e2b-it-turn-cpu-v2.json: peak working set 2646.1 MiB.
        memory: MemoryFootprint {
            gpu_ram: Measured::Mib(2127),
            gpu_vram: Measured::Mib(2210),
            cpu_ram: Measured::Mib(2647),
        },
    },
    CatalogModel {
        id: "gemma-4-e4b",
        name: "Gemma 4 Instruct E4B",
        group: ModelGroup::Medium,
        hf_repo: "ggml-org/gemma-4-E4B-it-GGUF",
        hf_file: "gemma-4-E4B-it-Q4_0.gguf",
        size_bytes: 4_590_807_392,
        sha256: "a555b900214b477d8880e7832e0b8925e139b0159640036b09fe472b6f2097f2",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        // typing-e4b-it-turn-cuda.json: peak working set 3564.0 MiB, VRAM 3800 MiB. Not run on the processor.
        memory: MemoryFootprint {
            gpu_ram: Measured::Mib(3564),
            gpu_vram: Measured::Mib(3800),
            cpu_ram: Measured::NotMeasured,
        },
    },
    CatalogModel {
        id: "qwen3-1.7b",
        name: "Qwen 3 Instruct 1.7B",
        group: ModelGroup::Light,
        hf_repo: "ggml-org/Qwen3-1.7B-GGUF",
        hf_file: "Qwen3-1.7B-Q4_K_M.gguf",
        size_bytes: 1_282_439_264,
        sha256: "d2387ca2dbfee2ffabce7120d3770dadca0b293052bc2f0e138fdc940d9bc7b5",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        // typing-qwen3-1.7b-turn-cuda.json: peak working set 1533.4 MiB, VRAM 1852 MiB. Not run on the processor.
        memory: MemoryFootprint {
            gpu_ram: Measured::Mib(1534),
            gpu_vram: Measured::Mib(1852),
            cpu_ram: Measured::NotMeasured,
        },
    },
    CatalogModel {
        id: "qwen3-4b",
        name: "Qwen 3 Instruct 4B",
        group: ModelGroup::Medium,
        hf_repo: "ggml-org/Qwen3-4B-GGUF",
        hf_file: "Qwen3-4B-Q4_K_M.gguf",
        size_bytes: 2_497_280_640,
        sha256: "ab27b9bfa375a178d6cba48f3ad892b94b7739659dcc7aae8058ce0ffed6b328",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "qwen3-8b",
        name: "Qwen 3 Instruct 8B",
        group: ModelGroup::Senior,
        // ggml-org publishes Qwen 3 8B only as Q8_0 and BF16; Q4_K_M is from the authors' own repository.
        hf_repo: "Qwen/Qwen3-8B-GGUF",
        hf_file: "Qwen3-8B-Q4_K_M.gguf",
        size_bytes: 5_027_783_488,
        sha256: "d98cdcbd03e17ce47681435b5150e34c1417f50b5c0019dd560e4882c5745785",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-3-1b",
        name: "Gemma 3 Instruct 1B",
        group: ModelGroup::Light,
        hf_repo: "ggml-org/gemma-3-1b-it-GGUF",
        hf_file: "gemma-3-1b-it-Q4_K_M.gguf",
        size_bytes: 806_058_240,
        sha256: "8ccc5cd1f1b3602548715ae25a66ed73fd5dc68a210412eea643eb20eb75a135",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-3-4b",
        name: "Gemma 3 Instruct 4B",
        group: ModelGroup::Medium,
        hf_repo: "ggml-org/gemma-3-4b-it-GGUF",
        hf_file: "gemma-3-4b-it-Q4_K_M.gguf",
        size_bytes: 2_489_757_856,
        sha256: "882e8d2db44dc554fb0ea5077cb7e4bc49e7342a1f0da57901c0802ea21a0863",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-4-26b-a4b",
        name: "Gemma 4 Instruct 26B A4B",
        group: ModelGroup::Senior,
        hf_repo: "ggml-org/gemma-4-26B-A4B-it-GGUF",
        hf_file: "gemma-4-26B-A4B-it-Q4_0.gguf",
        size_bytes: 14_618_145_824,
        sha256: "d208665ab1cd3a69f7a9a4bc59430e8448c8093d9b06334f566ac59d6d504a03",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "qwen3-30b-a3b",
        name: "Qwen 3 Instruct 30B A3B",
        group: ModelGroup::Senior,
        hf_repo: "ggml-org/Qwen3-30B-A3B-GGUF",
        hf_file: "Qwen3-30B-A3B-Q4_K_M.gguf",
        size_bytes: 18_556_686_240,
        sha256: "642a1eda167db5f55de673cbd19fd8b4aac69c766d01bdbeaf5820f457c7790d",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Ours,
        memory: NOT_MEASURED,
    },
    // The second part of the list: base models in the raw format, and instruct models the first part does
    // not have. Qwen 3 instruct 1.7B/4B/8B/30B A3B in another quantization would be the same weights as above and
    // are not repeated.
    CatalogModel {
        id: "qwen3-0.6b",
        name: "Qwen 3 Instruct 0.6B",
        group: ModelGroup::Light,
        hf_repo: "unsloth/Qwen3-0.6B-GGUF",
        hf_file: "Qwen3-0.6B-UD-Q6_K_XL.gguf",
        size_bytes: 576_467_648,
        sha256: "d7df206be8dfac0267b24b97b6f062b31a8655ef770a74e82a38c262efb570ba",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "qwen3-0.6b-base",
        name: "Qwen 3 0.6B",
        group: ModelGroup::Light,
        hf_repo: "mradermacher/Qwen3-0.6B-Base-i1-GGUF",
        hf_file: "Qwen3-0.6B-Base.i1-Q5_K_M.gguf",
        size_bytes: 444_415_392,
        sha256: "f34b5f13f6aab26fcb0245a247c62f9844fe52e82ca477dcbd83f7a30ccd8d79",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "qwen3-1.7b-base",
        name: "Qwen 3 1.7B",
        group: ModelGroup::Light,
        hf_repo: "mradermacher/Qwen3-1.7B-Base-i1-GGUF",
        hf_file: "Qwen3-1.7B-Base.i1-Q4_K_M.gguf",
        size_bytes: 1_107_409_248,
        sha256: "b3aac3227132b11e0ea8c818569f27c053ebde24d0b8530f3bd476e7ff33ee20",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "qwen3-4b-base",
        name: "Qwen 3 4B",
        group: ModelGroup::Medium,
        hf_repo: "mradermacher/Qwen3-4B-Base-i1-GGUF",
        hf_file: "Qwen3-4B-Base.i1-Q4_K_M.gguf",
        size_bytes: 2_497_280_960,
        sha256: "ff17d19ad5f8c7ddc205d1b8c6fadc360449f06a499440dce8c81db6302f19ac",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "qwen3-8b-base",
        name: "Qwen 3 8B",
        group: ModelGroup::Senior,
        hf_repo: "mradermacher/Qwen3-8B-Base-i1-GGUF",
        hf_file: "Qwen3-8B-Base.i1-Q4_K_M.gguf",
        size_bytes: 5_027_784_192,
        sha256: "983b5fac39c91e8167c150c2878a011878a3281c5412610342b33cb07a13e834",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "qwen3-30b-a3b-base",
        name: "Qwen 3 30B A3B",
        group: ModelGroup::Senior,
        hf_repo: "mradermacher/Qwen3-30B-A3B-Base-i1-GGUF",
        hf_file: "Qwen3-30B-A3B-Base.i1-Q3_K_M.gguf",
        size_bytes: 14_711_847_136,
        sha256: "6175471f9c45a6d08a6d763ab9fa495635978f4109a2405bc1e5dac66d316f20",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-3-270m",
        name: "Gemma 3 270M",
        group: ModelGroup::Light,
        hf_repo: "ggml-org/gemma-3-270m-GGUF",
        hf_file: "gemma-3-270m-Q8_0.gguf",
        size_bytes: 291_543_744,
        sha256: "e00cf79514204dfe2f4d6943f277ffea7fd8a4c8e955b4b7a869cfc157694881",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-3-1b-pt",
        name: "Gemma 3 1B",
        group: ModelGroup::Light,
        hf_repo: "mradermacher/gemma-3-1b-pt-i1-GGUF",
        hf_file: "gemma-3-1b-pt.i1-Q5_K_M.gguf",
        size_bytes: 851_344_512,
        sha256: "784aed5d4d86dc28e94141ed4b9dcf3b83e8be983a0ef58170aab1376adbb5a3",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-3-4b-pt",
        name: "Gemma 3 4B",
        group: ModelGroup::Medium,
        hf_repo: "mradermacher/gemma-3-4b-pt-i1-GGUF",
        hf_file: "gemma-3-4b-pt.i1-Q4_K_M.gguf",
        size_bytes: 2_489_756_704,
        sha256: "dd8d55199c411d004b356ee927ae72748544ea4a98cd4b44133bc17029afae10",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "smollm3-3b-base",
        name: "SmolLM 3 3B",
        group: ModelGroup::Medium,
        hf_repo: "mradermacher/SmolLM3-3B-Base-i1-GGUF",
        hf_file: "SmolLM3-3B-Base.i1-Q4_K_M.gguf",
        size_bytes: 1_915_300_672,
        sha256: "e78cceeeb9c55fa05a371b2e9e4e6256129964fca4aae551d12031a5da04e595",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "ministral-3-3b-base",
        name: "Ministral 3 3B",
        group: ModelGroup::Medium,
        hf_repo: "mradermacher/Ministral-3-3B-Base-2512-GGUF",
        hf_file: "Ministral-3-3B-Base-2512.Q4_K_M.gguf",
        size_bytes: 2_146_490_560,
        sha256: "ec4e0d6e3f247c2d9aa6a90c7bffc48a68a3f38651f1cfce0dd81bd53b415a3d",
        prompt_format: PromptFormat::Raw,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "phi-4-mini",
        name: "Phi 4 mini Instruct",
        group: ModelGroup::Medium,
        hf_repo: "unsloth/Phi-4-mini-instruct-GGUF",
        hf_file: "Phi-4-mini-instruct-Q4_K_M.gguf",
        size_bytes: 2_491_874_272,
        sha256: "88c00229914083cd112853aab84ed51b87bdf6b9ce42f532d8c85c7c63b1730a",
        prompt_format: PromptFormat::Turn,
        origin: Origin::Listed,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-4-e2b-base",
        name: "Gemma 4 E2B",
        group: ModelGroup::Light,
        hf_repo: "mradermacher/gemma-4-E2B-i1-GGUF",
        hf_file: "gemma-4-E2B.i1-Q4_K_M.gguf",
        size_bytes: 3_427_862_240,
        sha256: "3cc0e9c2b4bbffea7f3f6cfe1ffd1591f4dafe02c43f78952f1142a24172df65",
        prompt_format: PromptFormat::Raw,
        origin: Origin::StandIn,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-4-e4b-base",
        name: "Gemma 4 E4B",
        group: ModelGroup::Medium,
        hf_repo: "mradermacher/gemma-4-E4B-i1-GGUF",
        hf_file: "gemma-4-E4B.i1-Q5_K_M.gguf",
        size_bytes: 5_762_896_640,
        sha256: "6672b7962494139138c4c98b498ceb97c06c00dc9000e5fc1760046522ac6351",
        prompt_format: PromptFormat::Raw,
        origin: Origin::StandIn,
        memory: NOT_MEASURED,
    },
    CatalogModel {
        id: "gemma-4-26b-a4b-base",
        name: "Gemma 4 26B A4B",
        group: ModelGroup::Senior,
        hf_repo: "mradermacher/gemma-4-26B-A4B-i1-GGUF",
        hf_file: "gemma-4-26B-A4B.i1-Q4_K_M.gguf",
        size_bytes: 16_795_999_488,
        sha256: "24558f62309e85974a782837b67de9024ec8b6bedc9356c4cd5da410a8777a38",
        prompt_format: PromptFormat::Raw,
        origin: Origin::StandIn,
        memory: NOT_MEASURED,
    },
];

pub fn model(id: &str) -> Option<&'static CatalogModel> {
    MODELS.iter().find(|m| m.id == id)
}

/// Where the model comes from: the catalog or the user's own `.gguf` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelSource {
    Catalog { id: String },
    UserFile { path: PathBuf },
}

impl ModelSource {
    /// The catalog entry, or `None` for a user file or an id that is no longer in the catalog.
    pub fn catalog_model(&self) -> Option<&'static CatalogModel> {
        match self {
            ModelSource::Catalog { id } => model(id),
            ModelSource::UserFile { .. } => None,
        }
    }

    /// A user file: must have the `.gguf` extension and start with the GGUF magic bytes.
    pub fn user_file(path: &Path) -> Result<Self, UserModelError> {
        let is_gguf = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
        if !is_gguf {
            return Err(UserModelError::NotGgufExtension);
        }
        let mut magic = [0u8; 4];
        File::open(path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .map_err(|e| UserModelError::Unreadable(e.to_string()))?;
        if &magic != b"GGUF" {
            return Err(UserModelError::NotGgufContent);
        }
        Ok(ModelSource::UserFile { path: path.to_path_buf() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserModelError {
    NotGgufExtension,
    NotGgufContent,
    Unreadable(String),
}

impl fmt::Display for UserModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UserModelError::NotGgufExtension => write!(f, "the model file must have the .gguf extension"),
            UserModelError::NotGgufContent => write!(f, "the file is not a GGUF model (no GGUF header)"),
            UserModelError::Unreadable(e) => write!(f, "cannot read the model file: {e}"),
        }
    }
}

impl std::error::Error for UserModelError {}

/// Pinned llama.cpp release: nightly b12110, commit cd959bae, CUDA 13.4.
pub const LLAMA_RELEASE: &str = "b12110";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BundleKind {
    Cpu,
    Vulkan,
    Cuda,
    /// CUDA runtime libraries (`cudart64_13.dll`, `cublas64_13.dll`, `cublasLt64_13.dll`) needed by `Cuda`.
    Cudart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LibraryBundle {
    pub kind: BundleKind,
    pub file: &'static str,
    /// Directory the bundle is unpacked into, under the libraries directory of the application.
    pub dir: &'static str,
    pub size_bytes: u64,
    /// Lowercase hex sha256 (GitHub API `digest`).
    pub sha256: &'static str,
}

impl LibraryBundle {
    pub fn url(&self) -> String {
        format!("https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_RELEASE}/{}", self.file)
    }
}

pub const LIBRARY_BUNDLES: &[LibraryBundle] = &[
    LibraryBundle {
        kind: BundleKind::Cpu,
        dir: "cpu",
        file: "llama-b12110-bin-win-cpu-x64.zip",
        size_bytes: 24_708_445,
        sha256: "98901e327c252875accaf2d1bf364e10e868843b0b63468baad1aa945cdc5da2",
    },
    LibraryBundle {
        kind: BundleKind::Vulkan,
        dir: "vulkan",
        file: "llama-b12110-bin-win-vulkan-x64.zip",
        size_bytes: 37_661_146,
        sha256: "9732a5e48887ca54d0bfe4af4324dc85fd56cd8cda19b52df3542fa6ebe6874f",
    },
    LibraryBundle {
        kind: BundleKind::Cuda,
        dir: "cuda-13.4",
        file: "llama-b12110-bin-win-cuda-13.4-x64.zip",
        size_bytes: 169_175_655,
        sha256: "dc910a969190b5d42e189afd73117f6bbdd8dd8ed6586342c5e0b82cab62c673",
    },
    LibraryBundle {
        kind: BundleKind::Cudart,
        dir: "cudart-13.4",
        file: "cudart-llama-bin-win-cuda-13.4-x64.zip",
        size_bytes: 423_535_356,
        sha256: "738f8c251ac22b70c3ae6f83a10cf222725df0395246a2cf58f32bdb85fbe668",
    },
];

pub fn library_bundle(kind: BundleKind) -> &'static LibraryBundle {
    // Positions in LIBRARY_BUNDLES; the catalog test checks that each entry has the kind it is returned for.
    match kind {
        BundleKind::Cpu => &LIBRARY_BUNDLES[0],
        BundleKind::Vulkan => &LIBRARY_BUNDLES[1],
        BundleKind::Cuda => &LIBRARY_BUNDLES[2],
        BundleKind::Cudart => &LIBRARY_BUNDLES[3],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn is_sha256_hex(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    #[test]
    fn catalog_has_the_expected_models() {
        let ids: Vec<&str> = MODELS.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            [
                "gemma-4-e2b",
                "gemma-4-e4b",
                "qwen3-1.7b",
                "qwen3-4b",
                "qwen3-8b",
                "gemma-3-1b",
                "gemma-3-4b",
                "gemma-4-26b-a4b",
                "qwen3-30b-a3b",
                "qwen3-0.6b",
                "qwen3-0.6b-base",
                "qwen3-1.7b-base",
                "qwen3-4b-base",
                "qwen3-8b-base",
                "qwen3-30b-a3b-base",
                "gemma-3-270m",
                "gemma-3-1b-pt",
                "gemma-3-4b-pt",
                "smollm3-3b-base",
                "ministral-3-3b-base",
                "phi-4-mini",
                "gemma-4-e2b-base",
                "gemma-4-e4b-base",
                "gemma-4-26b-a4b-base"
            ]
        );
        let group = |g: ModelGroup| MODELS.iter().filter(|m| m.group == g).map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(
            group(ModelGroup::Light),
            ["gemma-4-e2b", "qwen3-1.7b", "gemma-3-1b", "qwen3-0.6b", "qwen3-0.6b-base", "qwen3-1.7b-base", "gemma-3-270m", "gemma-3-1b-pt", "gemma-4-e2b-base"]
        );
        assert_eq!(
            group(ModelGroup::Medium),
            ["gemma-4-e4b", "qwen3-4b", "gemma-3-4b", "qwen3-4b-base", "gemma-3-4b-pt", "smollm3-3b-base", "ministral-3-3b-base", "phi-4-mini", "gemma-4-e4b-base"]
        );
        assert_eq!(group(ModelGroup::Senior), ["qwen3-8b", "gemma-4-26b-a4b", "qwen3-30b-a3b", "qwen3-8b-base", "qwen3-30b-a3b-base", "gemma-4-26b-a4b-base"]);
        let big = model("qwen3-30b-a3b").unwrap();
        assert_eq!((big.size_bytes, big.memory.gpu_vram), (18_556_686_240, Measured::NotMeasured));
        // Names in the list: a base model without «Base», an instruct model with «Instruct».
        let names: HashSet<&str> = MODELS.iter().map(|m| m.name).collect();
        assert_eq!(names.len(), MODELS.len(), "every name is told apart in the list");
        assert_eq!(model("qwen3-1.7b").unwrap().name, "Qwen 3 Instruct 1.7B");
        assert_eq!(model("qwen3-1.7b-base").unwrap().name, "Qwen 3 1.7B");
        assert_eq!(model("gemma-4-e4b").unwrap().name, "Gemma 4 Instruct E4B");
    }

    /// The records of the listed files (repository, file, size in bytes).
    const LISTED_RECORDS: [(&str, &str, u64); 12] = [
        ("unsloth/Qwen3-0.6B-GGUF", "Qwen3-0.6B-UD-Q6_K_XL.gguf", 576_467_648),
        ("mradermacher/Qwen3-0.6B-Base-i1-GGUF", "Qwen3-0.6B-Base.i1-Q5_K_M.gguf", 444_415_392),
        ("mradermacher/Qwen3-1.7B-Base-i1-GGUF", "Qwen3-1.7B-Base.i1-Q4_K_M.gguf", 1_107_409_248),
        ("mradermacher/Qwen3-4B-Base-i1-GGUF", "Qwen3-4B-Base.i1-Q4_K_M.gguf", 2_497_280_960),
        ("mradermacher/Qwen3-8B-Base-i1-GGUF", "Qwen3-8B-Base.i1-Q4_K_M.gguf", 5_027_784_192),
        ("mradermacher/Qwen3-30B-A3B-Base-i1-GGUF", "Qwen3-30B-A3B-Base.i1-Q3_K_M.gguf", 14_711_847_136),
        ("ggml-org/gemma-3-270m-GGUF", "gemma-3-270m-Q8_0.gguf", 291_543_744),
        ("mradermacher/gemma-3-1b-pt-i1-GGUF", "gemma-3-1b-pt.i1-Q5_K_M.gguf", 851_344_512),
        ("mradermacher/gemma-3-4b-pt-i1-GGUF", "gemma-3-4b-pt.i1-Q4_K_M.gguf", 2_489_756_704),
        ("mradermacher/SmolLM3-3B-Base-i1-GGUF", "SmolLM3-3B-Base.i1-Q4_K_M.gguf", 1_915_300_672),
        ("mradermacher/Ministral-3-3B-Base-2512-GGUF", "Ministral-3-3B-Base-2512.Q4_K_M.gguf", 2_146_490_560),
        ("unsloth/Phi-4-mini-instruct-GGUF", "Phi-4-mini-instruct-Q4_K_M.gguf", 2_491_874_272),
    ];

    #[test]
    fn listed_files_match_their_records_and_their_format_follows_the_name() {
        let files: Vec<&CatalogModel> = MODELS.iter().filter(|m| m.origin == Origin::Listed).collect();
        assert_eq!(files.len(), LISTED_RECORDS.len());
        for (repo, file, size) in LISTED_RECORDS {
            let m = files.iter().find(|m| m.hf_file == file).unwrap_or_else(|| panic!("{file} is not in the catalog"));
            assert_eq!((m.hf_repo, m.size_bytes), (repo, size), "{file}");
        }
        let equivalents: Vec<&str> = MODELS.iter().filter(|m| m.origin == Origin::StandIn).map(|m| m.hf_file).collect();
        assert_eq!(equivalents, ["gemma-4-E2B.i1-Q4_K_M.gguf", "gemma-4-E4B.i1-Q5_K_M.gguf", "gemma-4-26B-A4B.i1-Q4_K_M.gguf"]);
        // The catalog's format agrees with the rule by the file name for every model of the second part, so
        // the request is the same whichever of the two decides (crate::prompt::prompt_frame takes raw if either says so).
        for m in MODELS.iter().filter(|m| m.origin != Origin::Ours) {
            let base = crate::prompt::is_base_model(m.hf_file);
            assert_eq!(m.prompt_format == PromptFormat::Raw, base, "{}: format {:?}", m.id, m.prompt_format);
        }
        let turn: Vec<&str> = MODELS.iter().filter(|m| m.origin != Origin::Ours && m.prompt_format == PromptFormat::Turn).map(|m| m.id).collect();
        assert_eq!(turn, ["qwen3-0.6b", "phi-4-mini"]);
    }

    #[test]
    fn entries_are_well_formed() {
        let mut ids = HashSet::new();
        for m in MODELS {
            assert!(ids.insert(m.id), "duplicate id {}", m.id);
            assert!(is_sha256_hex(m.sha256), "{}: bad sha256 {}", m.id, m.sha256);
            assert!(m.size_bytes > 0, "{}: zero size", m.id);
            assert!(m.hf_file.ends_with(".gguf"), "{}: {}", m.id, m.hf_file);
            assert_eq!(m.url(), format!("https://huggingface.co/{}/resolve/main/{}", m.hf_repo, m.hf_file));
        }
        let mut kinds = HashSet::new();
        for b in LIBRARY_BUNDLES {
            assert!(kinds.insert(format!("{:?}", b.kind)), "duplicate bundle {:?}", b.kind);
            assert!(is_sha256_hex(b.sha256), "{}: bad sha256", b.file);
            assert!(b.size_bytes > 0, "{}: zero size", b.file);
        }
        assert_eq!(kinds.len(), 4);
        for kind in [BundleKind::Cpu, BundleKind::Vulkan, BundleKind::Cuda, BundleKind::Cudart] {
            assert_eq!(library_bundle(kind).kind, kind);
        }
    }

    #[test]
    fn known_values() {
        let e2b = model("gemma-4-e2b").unwrap();
        assert_eq!(
            e2b.url(),
            "https://huggingface.co/ggml-org/gemma-4-E2B-it-GGUF/resolve/main/gemma-4-E2B-it-Q4_0.gguf"
        );
        assert_eq!(e2b.size_bytes, 2_841_481_184);
        assert_eq!(e2b.memory.gpu_vram.bytes(), Some(2210 << 20));
        assert_eq!(model("qwen3-8b").unwrap().memory.gpu_vram, Measured::NotMeasured);
        assert_eq!(model("qwen3-8b").unwrap().memory.gpu_vram.bytes(), None);
        assert!(model("gemma-4-e3b").is_none());
        let cuda = library_bundle(BundleKind::Cuda);
        assert_eq!(cuda.file, "llama-b12110-bin-win-cuda-13.4-x64.zip");
        assert_eq!(
            cuda.url(),
            "https://github.com/ggml-org/llama.cpp/releases/download/b12110/llama-b12110-bin-win-cuda-13.4-x64.zip"
        );
        assert_eq!(library_bundle(BundleKind::Cudart).size_bytes, 423_535_356);
        let dirs: Vec<&str> = LIBRARY_BUNDLES.iter().map(|b| b.dir).collect();
        assert_eq!(dirs, ["cpu", "vulkan", "cuda-13.4", "cudart-13.4"]);
    }

    #[test]
    fn model_source() {
        let dir = std::env::temp_dir().join(format!("wp-core-source-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("mine.GGUF");
        std::fs::write(&good, b"GGUF\x03\x00\x00\x00rest").unwrap();
        let fake = dir.join("fake.gguf");
        std::fs::write(&fake, b"PK\x03\x04zip").unwrap();
        let other = dir.join("model.bin");
        std::fs::write(&other, b"GGUF").unwrap();

        assert_eq!(ModelSource::user_file(&good), Ok(ModelSource::UserFile { path: good.clone() }));
        assert_eq!(ModelSource::user_file(&fake), Err(UserModelError::NotGgufContent));
        assert_eq!(ModelSource::user_file(&other), Err(UserModelError::NotGgufExtension));
        assert!(matches!(ModelSource::user_file(&dir.join("missing.gguf")), Err(UserModelError::Unreadable(_))));

        let src = ModelSource::Catalog { id: "qwen3-4b".into() };
        assert_eq!(src.catalog_model().unwrap().hf_file, "Qwen3-4B-Q4_K_M.gguf");
        assert_eq!(ModelSource::UserFile { path: good }.catalog_model(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
