//! Description of the machine the model runs on. Data only: detection through Windows APIs lives in
//! `writepilot-engine`, which fills these structures and may send them over the engine channel.

use serde::{Deserialize, Serialize};

/// Everything the model choice needs to know about the machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardware {
    pub cpu: Cpu,
    pub memory: Memory,
    pub gpus: Vec<Gpu>,
    pub power: Power,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cpu {
    pub name: String,
    pub physical_cores: u32,
    /// Performance cores on hybrid processors (Intel 12th gen and later); `None` when the processor does not
    /// report core classes, then all physical cores are equal.
    pub performance_cores: Option<u32>,
    pub logical_processors: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    /// Installed memory visible to the system, bytes.
    pub total_bytes: u64,
    /// Memory available right now, bytes.
    pub available_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gpu {
    pub name: String,
    pub vendor: GpuVendor,
    pub kind: GpuKind,
    /// Memory of the card itself (DXGI `DedicatedVideoMemory`), bytes.
    pub dedicated_memory_bytes: u64,
    /// System memory the card may borrow (DXGI `SharedSystemMemory`), bytes.
    pub shared_memory_bytes: u64,
    /// Version of the user-mode driver as Windows shows it (`32.0.15.8180`). Part of the key under which speed probe
    /// results are kept: a new driver can change the speed (the probe saw Vulkan 40 times slower on another day).
    pub driver_version: String,
    /// Locally unique id of the adapter (DXGI `AdapterLuid`, high part in the upper 32 bits): the key of the Windows
    /// GPU performance counters of this adapter.
    #[serde(default)]
    pub luid: Option<u64>,
    /// Dedicated video memory in use by all programs at detection time (Windows counter `GPU Adapter Memory /
    /// Dedicated Usage`), bytes; `None` when the counter could not be read. A probe inside one process does not see
    /// what other programs hold.
    #[serde(default)]
    pub dedicated_used_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    /// Any other vendor, with its PCI vendor id.
    Other(u32),
}

impl GpuVendor {
    /// Vendor from the PCI vendor id that DXGI and Vulkan report.
    pub fn from_pci_id(id: u32) -> Self {
        match id {
            0x10DE => GpuVendor::Nvidia,
            0x1002 | 0x1022 => GpuVendor::Amd,
            0x8086 => GpuVendor::Intel,
            other => GpuVendor::Other(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuKind {
    Discrete,
    Integrated,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Power {
    /// Mains power.
    Ac,
    Battery,
    Unknown,
}

/// The adapter LUID as one number: the high part in the upper 32 bits, as [`Gpu::luid`] keeps it.
pub fn luid(low_part: u32, high_part: i32) -> u64 {
    (u64::from(high_part as u32) << 32) | u64::from(low_part)
}

/// The adapter LUID in the instance name of a Windows GPU performance counter (`luid_0x00000000_0x0000D4E5_phys_0`,
/// high part first); `None` for any other name.
pub fn luid_of_counter_instance(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("luid_0x")?;
    let (high, rest) = rest.split_once("_0x")?;
    let low = rest.split('_').next()?;
    if high.len() != 8 || low.len() != 8 {
        return None;
    }
    Some((u64::from(u32::from_str_radix(high, 16).ok()?) << 32) | u64::from(u32::from_str_radix(low, 16).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pci_vendor_ids() {
        assert_eq!(GpuVendor::from_pci_id(0x10DE), GpuVendor::Nvidia);
        assert_eq!(GpuVendor::from_pci_id(0x1002), GpuVendor::Amd);
        assert_eq!(GpuVendor::from_pci_id(0x8086), GpuVendor::Intel);
        assert_eq!(GpuVendor::from_pci_id(0x5143), GpuVendor::Other(0x5143));
    }

    #[test]
    fn counter_instances_name_the_adapter() {
        assert_eq!(luid_of_counter_instance("luid_0x00000000_0x0000D4E5_phys_0"), Some(0xD4E5));
        assert_eq!(luid_of_counter_instance("luid_0x00000001_0x0001A2B3_phys_1"), Some(0x1_0001_A2B3));
        assert_eq!(luid(0x0001_A2B3, 1), 0x1_0001_A2B3);
        assert_eq!(luid(0xD4E5, 0), luid_of_counter_instance("luid_0x00000000_0x0000d4e5_phys_0").unwrap());
        assert_eq!(luid_of_counter_instance("_Total"), None);
        assert_eq!(luid_of_counter_instance("luid_0x0_0x1_phys_0"), None);
        assert_eq!(luid_of_counter_instance("luid_0x0000000g_0x0000D4E5_phys_0"), None);
    }

    #[test]
    fn serde_round_trip() {
        let hw = Hardware {
            cpu: Cpu {
                name: "Intel Core Ultra 9 285K".into(),
                physical_cores: 24,
                performance_cores: Some(8),
                logical_processors: 24,
            },
            memory: Memory { total_bytes: 64 << 30, available_bytes: 40 << 30 },
            gpus: vec![Gpu {
                name: "NVIDIA GeForce RTX 5080".into(),
                vendor: GpuVendor::Nvidia,
                kind: GpuKind::Discrete,
                dedicated_memory_bytes: 16 << 30,
                shared_memory_bytes: 32 << 30,
                driver_version: "32.0.15.8180".into(),
                luid: Some(0x1_0000_d4e5),
                dedicated_used_bytes: Some(15 << 30),
            }],
            power: Power::Ac,
        };
        let json = serde_json::to_string(&hw).unwrap();
        assert!(json.contains("\"vendor\":\"Nvidia\""), "{json}");
        assert!(json.contains("\"power\":\"Ac\""), "{json}");
        let back: Hardware = serde_json::from_str(&json).unwrap();
        assert_eq!(back, hw);
        // A description saved before the adapter id and the system-wide usage existed still reads.
        let old = json.replace(",\"luid\":4295021797,\"dedicated_used_bytes\":16106127360", "");
        assert_ne!(old, json);
        let back: Hardware = serde_json::from_str(&old).unwrap();
        assert_eq!((back.gpus[0].luid, back.gpus[0].dedicated_used_bytes), (None, None));
    }
}
