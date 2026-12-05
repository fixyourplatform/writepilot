//! Choice of accelerator and model.
//!
//! The flow on a machine: [`accelerator_order`] gives the devices to try; for each, the engine runs a short speed
//! probe and [`choose_device`] keeps an accelerator only if it beats the processor. Then [`candidates`] lists the
//! catalog models that fit the memory of the chosen device, largest first, and [`choose_model`] takes the first
//! one whose speed probe meets the latency target.

use serde::{Deserialize, Serialize};

use crate::catalog::{CatalogModel, Measured};
use crate::hardware::{Gpu, GpuKind, GpuVendor, Hardware};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Extra memory for the second context of the same model (Rewrite runs beside suggestions).
/// Measured on Gemma 4 E2B with CUDA: 2958 MiB of video memory with two contexts against 2286 MiB with one
/// Other models were not measured; the same figure is used for them and
/// for the processor, where the second set of compute buffers sits in system memory.
pub const SECOND_CONTEXT_BYTES: u64 = 672 * MIB;

/// Added to the file size of a model whose memory the probe did not measure. Basis: Qwen 3 1.7B took 1852 MiB of
/// video memory for a 1223 MiB file (+629 MiB of context cache and compute buffers), rounded up to 1 GiB.
pub const UNMEASURED_OVERHEAD_BYTES: u64 = GIB;

/// Video memory left free after loading. Free memory is read right before the load, but the desktop compositor and
/// other programs keep allocating afterwards, and a failed allocation in the middle of work kills the worker.
pub const VRAM_HEADROOM_BYTES: u64 = 512 * MIB;

/// System memory kept for Windows and the user's programs when the model runs on the processor: a Windows 11 desktop
/// with a browser open takes about this much on its own.
pub const SYSTEM_RAM_RESERVE_BYTES: u64 = 4 * GIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Accelerator {
    Cuda,
    Vulkan,
    Cpu,
}

impl Accelerator {
    pub fn is_gpu(self) -> bool {
        self != Accelerator::Cpu
    }
}

/// An accelerator on a concrete card: `gpu` is the index into [`Hardware::gpus`], `None` for the processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub accelerator: Accelerator,
    pub gpu: Option<usize>,
}

impl Device {
    pub const CPU: Device = Device { accelerator: Accelerator::Cpu, gpu: None };
}

/// Devices to try, best first; the processor is always last.
///
/// - discrete NVIDIA: CUDA, then Vulkan on the same card, then the processor;
/// - discrete AMD, Intel or another vendor: Vulkan, then the processor;
/// - integrated graphics only: the processor. In the probe, Intel integrated graphics through Vulkan was slower than
///   the processor (worst 5 % to the first word 274 ms against 131 ms), and its first Vulkan run takes 22 s of shader
///   compilation, so it is not even tried. A card of unknown kind is treated as discrete: the speed probe then
///   rejects it if it is slower than the processor.
///
/// Among several cards the one with more dedicated memory wins, NVIDIA first.
pub fn accelerator_order(hw: &Hardware) -> Vec<Device> {
    let usable = |g: &Gpu| g.kind != GpuKind::Integrated;
    let best = hw
        .gpus
        .iter()
        .enumerate()
        .filter(|(_, g)| usable(g))
        .max_by_key(|(_, g)| (g.vendor == GpuVendor::Nvidia, g.dedicated_memory_bytes));
    let mut order = Vec::new();
    if let Some((index, gpu)) = best {
        if gpu.vendor == GpuVendor::Nvidia {
            order.push(Device { accelerator: Accelerator::Cuda, gpu: Some(index) });
        }
        order.push(Device { accelerator: Accelerator::Vulkan, gpu: Some(index) });
    }
    order.push(Device::CPU);
    order
}

/// Memory a model needs on an accelerator with both contexts (suggestions and Rewrite), without headroom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryNeed {
    pub bytes: u64,
    /// `true` when the model's own figure is not measured and was estimated from the file size.
    pub estimated: bool,
}

pub fn memory_need(model: &CatalogModel, accelerator: Accelerator) -> MemoryNeed {
    let measured = if accelerator.is_gpu() { model.memory.gpu_vram } else { model.memory.cpu_ram };
    let (base, estimated) = match measured {
        Measured::Mib(_) => (measured.bytes().unwrap_or(0), false),
        Measured::NotMeasured => (model.size_bytes + UNMEASURED_OVERHEAD_BYTES, true),
    };
    MemoryNeed { bytes: base + SECOND_CONTEXT_BYTES, estimated }
}

/// Memory the model may take on the processor: installed memory minus the reserve for the system.
pub fn cpu_budget(hw: &Hardware) -> u64 {
    hw.memory.total_bytes.saturating_sub(SYSTEM_RAM_RESERVE_BYTES)
}

/// Memory the model may take on a card, from its free video memory read right before loading.
pub fn gpu_budget(free_vram_bytes: u64) -> u64 {
    free_vram_bytes.saturating_sub(VRAM_HEADROOM_BYTES)
}

/// Whether the model with both contexts fits the budget ([`cpu_budget`] or [`gpu_budget`]).
pub fn fits(model: &CatalogModel, accelerator: Accelerator, budget_bytes: u64) -> bool {
    memory_need(model, accelerator).bytes <= budget_bytes
}

/// Catalog models that fit, from the largest file to the smallest.
pub fn candidates(models: &[CatalogModel], accelerator: Accelerator, budget_bytes: u64) -> Vec<&CatalogModel> {
    let mut list: Vec<&CatalogModel> = models.iter().filter(|m| fits(m, accelerator, budget_bytes)).collect();
    list.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then_with(|| a.id.cmp(b.id)));
    list
}

/// Result of the speed probe of one model on the chosen device: worst 5 % of time from a key press to the first
/// whole word of the suggestion, milliseconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSpeed {
    pub model_id: String,
    pub first_word_p95_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelChoice<'a> {
    pub model: &'a CatalogModel,
    /// `false`: no candidate meets the latency target, this is the lightest one. This case must be
    /// reported, so the caller must not hide it.
    pub keeps_up: bool,
}

/// The first candidate (largest first) whose probe meets `target_p95_ms`; candidates without a probe result are
/// skipped. If none meets it, the lightest candidate with `keeps_up: false`. `None` only for an empty list.
pub fn choose_model<'a>(candidates: &[&'a CatalogModel], speeds: &[ModelSpeed], target_p95_ms: f64) -> Option<ModelChoice<'a>> {
    let p95 = |id: &str| speeds.iter().find(|s| s.model_id == id).map(|s| s.first_word_p95_ms);
    if let Some(model) = candidates.iter().find(|m| p95(m.id).is_some_and(|t| t <= target_p95_ms)) {
        return Some(ModelChoice { model, keeps_up: true });
    }
    candidates.last().map(|model| ModelChoice { model, keeps_up: false })
}

/// Speed probe of one device with the same model: worst 5 % to the first word, milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DeviceSpeed {
    pub device: Device,
    pub first_word_p95_ms: f64,
}

/// An accelerator is taken only if it is faster than the processor.
pub fn accelerator_beats_cpu(accelerator_p95_ms: f64, cpu_p95_ms: f64) -> bool {
    accelerator_p95_ms < cpu_p95_ms
}

/// The first device of `order` that beats the processor in the probe. Devices without a result (failed to load)
/// are skipped. Without a processor result nothing can be compared, so the processor is returned.
pub fn choose_device(order: &[Device], speeds: &[DeviceSpeed]) -> Device {
    let p95 = |d: &Device| speeds.iter().find(|s| s.device == *d).map(|s| s.first_word_p95_ms);
    let Some(cpu) = p95(&Device::CPU) else { return Device::CPU };
    order
        .iter()
        .filter(|d| d.accelerator.is_gpu())
        .find(|d| p95(d).is_some_and(|t| accelerator_beats_cpu(t, cpu)))
        .copied()
        .unwrap_or(Device::CPU)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{MODELS, Origin};

    /// The models of the first-model rule's era: the catalog models added later are for the user's
    /// own choice and does not take part in these cases.
    fn ours() -> &'static [CatalogModel] {
        static OURS: std::sync::OnceLock<Vec<CatalogModel>> = std::sync::OnceLock::new();
        OURS.get_or_init(|| MODELS.iter().filter(|m| m.origin == Origin::Ours).copied().collect())
    }
    use crate::hardware::{Cpu, Memory, Power};

    fn machine(gpus: Vec<Gpu>, ram_gib: u64) -> Hardware {
        Hardware {
            cpu: Cpu { name: "test cpu".into(), physical_cores: 8, performance_cores: None, logical_processors: 16 },
            memory: Memory { total_bytes: ram_gib * GIB, available_bytes: ram_gib * GIB / 2 },
            gpus,
            power: Power::Ac,
        }
    }

    fn gpu(name: &str, vendor: GpuVendor, kind: GpuKind, dedicated_mib: u64) -> Gpu {
        Gpu {
            name: name.into(),
            vendor,
            kind,
            dedicated_memory_bytes: dedicated_mib * MIB,
            shared_memory_bytes: 16 * GIB,
            driver_version: "31.0.101.5590".into(),
            luid: None,
            dedicated_used_bytes: None,
        }
    }

    fn ids(list: &[&CatalogModel]) -> Vec<&'static str> {
        list.iter().map(|m| m.id).collect()
    }

    fn speed(id: &str, p95: f64) -> ModelSpeed {
        ModelSpeed { model_id: id.into(), first_word_p95_ms: p95 }
    }

    const CUDA0: Device = Device { accelerator: Accelerator::Cuda, gpu: Some(0) };
    const VULKAN0: Device = Device { accelerator: Accelerator::Vulkan, gpu: Some(0) };

    #[test]
    fn rtx_with_16_gb() {
        // A machine with an RTX 5080 next to Intel integrated graphics (index 1 is the RTX).
        let hw = machine(
            vec![
                gpu("Intel Graphics", GpuVendor::Intel, GpuKind::Integrated, 128),
                gpu("NVIDIA GeForce RTX 5080", GpuVendor::Nvidia, GpuKind::Discrete, 16303),
            ],
            64,
        );
        assert_eq!(
            accelerator_order(&hw),
            [
                Device { accelerator: Accelerator::Cuda, gpu: Some(1) },
                Device { accelerator: Accelerator::Vulkan, gpu: Some(1) },
                Device::CPU,
            ]
        );
        // Free memory before load in the probe: 14985 MiB.
        let list = candidates(ours(), Accelerator::Cuda, gpu_budget(14985 * MIB));
        assert_eq!(
            ids(&list),
            ["qwen3-8b", "gemma-4-e4b", "gemma-4-e2b", "qwen3-4b", "gemma-3-4b", "qwen3-1.7b", "gemma-3-1b"]
        );
        // Probe: Qwen 3 8B misses a 40 ms target, Gemma 4 E4B meets it (27.6 ms measured).
        let speeds = [speed("qwen3-8b", 52.0), speed("gemma-4-e4b", 27.6), speed("gemma-4-e2b", 14.7)];
        let choice = choose_model(&list, &speeds, 40.0).unwrap();
        assert_eq!((choice.model.id, choice.keeps_up), ("gemma-4-e4b", true));
    }

    #[test]
    fn laptop_with_integrated_graphics_and_8_gb() {
        let hw = machine(vec![gpu("Intel Iris Xe", GpuVendor::Intel, GpuKind::Integrated, 128)], 8);
        assert_eq!(accelerator_order(&hw), [Device::CPU]);
        assert_eq!(cpu_budget(&hw), 4 * GIB);
        // E2B on the processor: 2647 MiB measured + 672 MiB second context = 3319 MiB, fits 4096 MiB.
        // Qwen 3 4B, not measured: 2497280640 bytes + 1 GiB + 672 MiB = 4275665536 bytes, just under 4 GiB.
        // Gemma 4 E4B and Qwen 3 8B (files over 4 GiB) do not fit.
        let list = candidates(ours(), Accelerator::Cpu, cpu_budget(&hw));
        assert_eq!(ids(&list), ["gemma-4-e2b", "qwen3-4b", "gemma-3-4b", "qwen3-1.7b", "gemma-3-1b"]);
        assert_eq!(memory_need(crate::catalog::model("gemma-4-e2b").unwrap(), Accelerator::Cpu).bytes, 3319 * MIB);
        assert_eq!(
            memory_need(crate::catalog::model("qwen3-4b").unwrap(), Accelerator::Cpu),
            MemoryNeed { bytes: 2_497_280_640 + GIB + 672 * MIB, estimated: true }
        );
        // On the processor with a 150 ms target only the small models keep up.
        let speeds = [
            speed("gemma-4-e2b", 213.0),
            speed("qwen3-4b", 260.0),
            speed("gemma-3-4b", 240.0),
            speed("qwen3-1.7b", 120.0),
            speed("gemma-3-1b", 70.0),
        ];
        let choice = choose_model(&list, &speeds, 150.0).unwrap();
        assert_eq!((choice.model.id, choice.keeps_up), ("qwen3-1.7b", true));
    }

    #[test]
    fn card_with_4_gb_where_the_second_context_does_not_fit() {
        let hw = machine(vec![gpu("Radeon RX 6500 XT", GpuVendor::Amd, GpuKind::Discrete, 4096)], 16);
        assert_eq!(accelerator_order(&hw), [VULKAN0, Device::CPU]);
        // 3000 MiB free: Gemma 4 E2B alone (2210 MiB + 512 MiB headroom) would fit, with the Rewrite context
        // (+672 MiB) it does not; Qwen 3 1.7B needs 1852 + 672 = 2524 MiB > 2488 MiB budget.
        let budget = gpu_budget(3000 * MIB);
        assert_eq!(budget, 2488 * MIB);
        let e2b = crate::catalog::model("gemma-4-e2b").unwrap();
        assert!(2210 * MIB <= budget);
        assert!(!fits(e2b, Accelerator::Vulkan, budget));
        let list = candidates(ours(), Accelerator::Vulkan, budget);
        // Gemma 3 1B, not measured: 806058240 bytes (769 MiB) + 1 GiB + 672 MiB = 2465 MiB fits.
        assert_eq!(ids(&list), ["gemma-3-1b"]);
        // With 3600 MiB free (budget 3088 MiB): E2B (2882), Qwen 3 1.7B (2524), Gemma 3 1B (2465) fit.
        let list = candidates(ours(), Accelerator::Vulkan, gpu_budget(3600 * MIB));
        assert_eq!(ids(&list), ["gemma-4-e2b", "qwen3-1.7b", "gemma-3-1b"]);
        assert_eq!(choose_model(&[], &[], 100.0), None);
    }

    #[test]
    fn nobody_keeps_up() {
        let list = candidates(ours(), Accelerator::Cpu, 6 * GIB);
        assert_eq!(ids(&list).last(), Some(&"gemma-3-1b"));
        let speeds: Vec<ModelSpeed> = list.iter().map(|m| speed(m.id, 400.0)).collect();
        let choice = choose_model(&list, &speeds, 150.0).unwrap();
        assert_eq!((choice.model.id, choice.keeps_up), ("gemma-3-1b", false));
        // A model without a probe result is not chosen as keeping up, even if it is first.
        let speeds = [speed("gemma-3-1b", 90.0)];
        let choice = choose_model(&list, &speeds, 150.0).unwrap();
        assert_eq!((choice.model.id, choice.keeps_up), ("gemma-3-1b", true));
        // The target is inclusive.
        let speeds = [speed("gemma-4-e2b", 150.0)];
        assert_eq!(choose_model(&list, &speeds, 150.0).unwrap().model.id, "gemma-4-e2b");
    }

    #[test]
    fn gpu_slower_than_cpu() {
        let hw = machine(vec![gpu("NVIDIA GeForce RTX 3060", GpuVendor::Nvidia, GpuKind::Discrete, 12288)], 32);
        let order = accelerator_order(&hw);
        assert_eq!(order, [CUDA0, VULKAN0, Device::CPU]);
        // The "40 times slower Vulkan" case from the probe, and CUDA failed to load (no result).
        let speeds = [
            DeviceSpeed { device: VULKAN0, first_word_p95_ms: 640.0 },
            DeviceSpeed { device: Device::CPU, first_word_p95_ms: 131.0 },
        ];
        assert_eq!(choose_device(&order, &speeds), Device::CPU);
        // Equal is not faster.
        let speeds = [
            DeviceSpeed { device: CUDA0, first_word_p95_ms: 131.0 },
            DeviceSpeed { device: Device::CPU, first_word_p95_ms: 131.0 },
        ];
        assert_eq!(choose_device(&order, &speeds), Device::CPU);
        // CUDA slower, Vulkan faster: Vulkan.
        let speeds = [
            DeviceSpeed { device: CUDA0, first_word_p95_ms: 300.0 },
            DeviceSpeed { device: VULKAN0, first_word_p95_ms: 15.9 },
            DeviceSpeed { device: Device::CPU, first_word_p95_ms: 131.0 },
        ];
        assert_eq!(choose_device(&order, &speeds), VULKAN0);
        // Both faster: the first in order.
        let speeds = [
            DeviceSpeed { device: VULKAN0, first_word_p95_ms: 15.9 },
            DeviceSpeed { device: CUDA0, first_word_p95_ms: 14.7 },
            DeviceSpeed { device: Device::CPU, first_word_p95_ms: 131.0 },
        ];
        assert_eq!(choose_device(&order, &speeds), CUDA0);
        // No processor result: nothing to compare with.
        let speeds = [DeviceSpeed { device: CUDA0, first_word_p95_ms: 14.7 }];
        assert_eq!(choose_device(&order, &speeds), Device::CPU);
        assert!(accelerator_beats_cpu(14.7, 131.0));
        assert!(!accelerator_beats_cpu(274.0, 131.0));
    }

    #[test]
    fn unknown_kind_and_several_cards() {
        let hw = machine(
            vec![
                gpu("Intel Arc A770", GpuVendor::Intel, GpuKind::Discrete, 16384),
                gpu("Some card", GpuVendor::Other(0x1234), GpuKind::Unknown, 2048),
                gpu("NVIDIA GeForce GTX 1650", GpuVendor::Nvidia, GpuKind::Unknown, 4096),
            ],
            16,
        );
        assert_eq!(
            accelerator_order(&hw),
            [
                Device { accelerator: Accelerator::Cuda, gpu: Some(2) },
                Device { accelerator: Accelerator::Vulkan, gpu: Some(2) },
                Device::CPU,
            ]
        );
        let hw = machine(vec![gpu("Intel Arc A770", GpuVendor::Intel, GpuKind::Discrete, 16384)], 16);
        assert_eq!(accelerator_order(&hw), [VULKAN0, Device::CPU]);
        assert_eq!(accelerator_order(&machine(vec![], 16)), [Device::CPU]);
    }
}
