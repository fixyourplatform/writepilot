//! Detection of the machine through Windows: processor cores and classes, memory, video cards, power.
//! Fills `writepilot_core::hardware::Hardware`; the choice itself lives in `writepilot_core`.
//!
//! - Processor: cores and their efficiency classes from `GetLogicalProcessorInformationEx`; on a hybrid processor the
//!   performance cores are those of the highest class. The name from the registry key Windows fills at boot.
//! - Memory: `GlobalMemoryStatusEx`.
//! - Video cards: DXGI adapters (the software adapter of Microsoft is not a card), their memory, and the user-mode
//!   driver version (`CheckInterfaceSupport`). Whether a card is integrated comes from DXCore (`IsIntegrated`), matched
//!   by the adapter LUID; where DXCore has no answer the kind is unknown.
//! - Video memory in use by all programs: the performance counter `\GPU Adapter Memory(*)\Dedicated Usage` through
//!   PDH, matched to the adapter by its LUID ([`dedicated_usage`]). A probe inside one process does not see what other
//!   programs hold on the card.
//! - Power: `GetSystemPowerStatus`; a machine without a system battery is on mains.
//! - Free disk space of the models folder: `GetDiskFreeSpaceExW` ([`disk_free`]).

use std::ffi::c_void;

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::DXCore::{
    DXCORE_ADAPTER_ATTRIBUTE_D3D11_GRAPHICS, DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE, DXCoreCreateAdapterFactory, IDXCoreAdapter,
    IDXCoreAdapterFactory, IDXCoreAdapterList, InstanceLuid, IsIntegrated,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GlobalMemoryStatusEx, MEMORYSTATUSEX, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::core::{GUID, Interface, PCWSTR, w};
use writepilot_core::hardware::{Cpu, Gpu, GpuKind, GpuVendor, Hardware, Memory, Power, luid, luid_of_counter_instance};

/// PCI vendor id of Microsoft: the Basic Render Driver and other software adapters.
const MICROSOFT_VENDOR: u32 = 0x1414;

/// Free bytes on the disk of `dir` available to this user (quotas counted), from `GetDiskFreeSpaceExW`; the nearest
/// existing parent is asked when `dir` is not there yet (the models folder before the first download). `None` when
/// Windows does not answer.
pub fn disk_free(dir: &std::path::Path) -> Option<u64> {
    let at = dir.ancestors().find(|p| p.exists())?;
    let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(at.as_os_str()).chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is a NUL-terminated path alive during the call; the out pointer is a local u64.
    unsafe { windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

pub fn detect() -> Result<Hardware, String> {
    Ok(Hardware { cpu: cpu()?, memory: memory()?, gpus: gpus()?, power: power() })
}

/// One processor core as Windows describes it.
struct Core {
    efficiency_class: u8,
    logical: u32,
}

fn cores() -> Result<Vec<Core>, String> {
    let mut len = 0u32;
    // SAFETY: a size query with no buffer; Windows writes the needed length.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return Err("GetLogicalProcessorInformationEx returned no size".into());
    }
    // u64 elements keep the buffer aligned for the records (they hold pointer-sized masks).
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer is at least `len` bytes and suitably aligned; Windows fills it with variable-size records.
    unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX), &mut len) }
        .map_err(|e| format!("GetLogicalProcessorInformationEx: {e}"))?;
    let base = buf.as_ptr() as *const u8;
    let mut cores = Vec::new();
    let mut offset = 0usize;
    while offset < len as usize {
        // SAFETY: `offset` is the start of a record inside the filled part of the buffer; each record states its own
        // size. Only processor-core records were asked for. The group masks follow the record header in place.
        let (size, core) = unsafe {
            let rec = &*(base.add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
            let p = &rec.Anonymous.Processor;
            let masks = std::slice::from_raw_parts(p.GroupMask.as_ptr(), usize::from(p.GroupCount));
            let logical = masks.iter().map(|m| m.Mask.count_ones()).sum();
            (rec.Size as usize, Core { efficiency_class: p.EfficiencyClass, logical })
        };
        if size == 0 {
            break;
        }
        cores.push(core);
        offset += size;
    }
    Ok(cores)
}

fn cpu() -> Result<Cpu, String> {
    let cores = cores()?;
    let top = cores.iter().map(|c| c.efficiency_class).max().unwrap_or(0);
    let hybrid = cores.iter().any(|c| c.efficiency_class != top);
    Ok(Cpu {
        name: cpu_name().unwrap_or_else(|| "unknown processor".into()),
        physical_cores: cores.len() as u32,
        performance_cores: hybrid.then(|| cores.iter().filter(|c| c.efficiency_class == top).count() as u32),
        logical_processors: cores.iter().map(|c| c.logical).sum(),
    })
}

fn cpu_name() -> Option<String> {
    let mut buf = [0u16; 256];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: the value is read into a local buffer of `size` bytes; Windows writes at most that and the actual size.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0"),
            w!("ProcessorNameString"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
    };
    if r.is_err() {
        return None;
    }
    let chars = (size as usize / 2).min(buf.len());
    let name = String::from_utf16_lossy(&buf[..chars]).trim_end_matches('\0').trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn memory() -> Result<Memory, String> {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: the struct is initialised with its length as the API requires.
    unsafe { GlobalMemoryStatusEx(&mut m) }.map_err(|e| format!("GlobalMemoryStatusEx: {e}"))?;
    Ok(Memory { total_bytes: m.ullTotalPhys, available_bytes: m.ullAvailPhys })
}

/// The power state from `GetSystemPowerStatus`: the `PowerSource` of Battery settings.
pub fn power() -> Power {
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: writes into a local struct.
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
        return Power::Unknown;
    }
    // BatteryFlag 128: no system battery (a desktop) — always on mains.
    match (s.ACLineStatus, s.BatteryFlag) {
        (_, 128) => Power::Ac,
        (1, _) => Power::Ac,
        (0, _) => Power::Battery,
        _ => Power::Unknown,
    }
}

/// Windows shows a driver version as four 16-bit parts of the 64-bit number.
fn driver_version(v: i64) -> String {
    let v = v as u64;
    format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xFFFF, (v >> 16) & 0xFFFF, v & 0xFFFF)
}

fn luid_key(l: LUID) -> (u32, i32) {
    (l.LowPart, l.HighPart)
}

/// Adapters DXCore marks as integrated, by LUID; empty when DXCore is not available (older Windows 10).
fn integrated_luids() -> Option<Vec<((u32, i32), bool)>> {
    // SAFETY: COM factory and list calls with valid arguments; property buffers are locals of the documented size
    // (LUID: 8 bytes, IsIntegrated: a one-byte bool).
    unsafe {
        let factory: IDXCoreAdapterFactory = DXCoreCreateAdapterFactory().ok()?;
        let mut out = Vec::new();
        for attr in [DXCORE_ADAPTER_ATTRIBUTE_D3D11_GRAPHICS, DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE] {
            let Ok(list) = factory.CreateAdapterList::<IDXCoreAdapterList>(&[attr]) else { continue };
            for i in 0..list.GetAdapterCount() {
                let Ok(adapter) = list.GetAdapter::<IDXCoreAdapter>(i) else { continue };
                let mut luid = LUID::default();
                let mut integrated = 0u8;
                if adapter.GetProperty(InstanceLuid, size_of::<LUID>(), &mut luid as *mut LUID as *mut c_void).is_ok()
                    && adapter.GetProperty(IsIntegrated, 1, &mut integrated as *mut u8 as *mut c_void).is_ok()
                {
                    out.push((luid_key(luid), integrated != 0));
                }
            }
        }
        Some(out)
    }
}

/// A PDH query, closed on drop.
struct Query(PDH_HQUERY);

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: the query was opened by PdhOpenQueryW and is closed exactly once.
        unsafe { PdhCloseQuery(self.0) };
    }
}

/// Dedicated video memory in use by all programs on every adapter, as (LUID, bytes): the Windows performance counter
/// `\GPU Adapter Memory(*)\Dedicated Usage`. An adapter with several instances (one per physical part) gets their sum.
pub fn dedicated_usage() -> Result<Vec<(u64, u64)>, String> {
    // SAFETY: PDH calls with out-pointers to locals; the item buffer is sized by the first call (in bytes, rounded up
    // to whole items) and outlives the second; the names it points to live inside that buffer.
    unsafe {
        let mut q = PDH_HQUERY::default();
        let rc = PdhOpenQueryW(PCWSTR::null(), 0, &mut q);
        if rc != 0 {
            return Err(format!("PdhOpenQueryW: {rc:#x}"));
        }
        let query = Query(q);
        let mut counter = PDH_HCOUNTER::default();
        let rc = PdhAddEnglishCounterW(query.0, w!("\\GPU Adapter Memory(*)\\Dedicated Usage"), 0, &mut counter);
        if rc != 0 {
            return Err(format!("GPU memory counter not available: {rc:#x}"));
        }
        let rc = PdhCollectQueryData(query.0);
        if rc != 0 {
            return Err(format!("PdhCollectQueryData: {rc:#x}"));
        }
        let (mut size, mut count) = (0u32, 0u32);
        let rc = PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut size, &mut count, None);
        if rc != PDH_MORE_DATA {
            return Err(format!("PdhGetFormattedCounterArrayW (size): {rc:#x}"));
        }
        let item = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); (size as usize).div_ceil(item)];
        let rc = PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut size, &mut count, Some(items.as_mut_ptr()));
        if rc != 0 {
            return Err(format!("PdhGetFormattedCounterArrayW: {rc:#x}"));
        }
        let mut out: Vec<(u64, u64)> = Vec::new();
        for it in items.iter().take(count as usize) {
            // 0 = valid data, 1 = new data; anything else is not a value
            if it.FmtValue.CStatus > 1 {
                continue;
            }
            let Some(id) = it.szName.to_string().ok().and_then(|n| luid_of_counter_instance(&n)) else { continue };
            let bytes = it.FmtValue.Anonymous.largeValue.max(0) as u64;
            match out.iter_mut().find(|(l, _)| *l == id) {
                Some(e) => e.1 += bytes,
                None => out.push((id, bytes)),
            }
        }
        Ok(out)
    }
}

/// Dedicated video memory in use by all programs on the adapter `luid` ([`dedicated_usage`]).
pub fn adapter_dedicated_used(luid: u64) -> Result<u64, String> {
    dedicated_usage()?.into_iter().find(|(l, _)| *l == luid).map(|(_, b)| b).ok_or_else(|| format!("no GPU memory counter for adapter {luid:#x}"))
}

fn gpus() -> Result<Vec<Gpu>, String> {
    let kinds = integrated_luids().unwrap_or_default();
    let usage = dedicated_usage().unwrap_or_default();
    // SAFETY: DXGI factory and adapter enumeration with valid arguments; the description is written into a local.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
        let mut found: Vec<((u32, u32, u32, u32), Option<bool>, Gpu)> = Vec::new();
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let adapter: IDXGIAdapter1 = adapter;
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || desc.VendorId == MICROSOFT_VENDOR {
                continue;
            }
            let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let iid: GUID = IDXGIDevice::IID;
            let driver = adapter.CheckInterfaceSupport(&iid).map(driver_version).unwrap_or_default();
            let key = luid_key(desc.AdapterLuid);
            let known = kinds.iter().find(|(l, _)| *l == key).map(|(_, integrated)| *integrated);
            let kind = match known {
                Some(true) => GpuKind::Integrated,
                Some(false) => GpuKind::Discrete,
                None => GpuKind::Unknown,
            };
            let pci = (desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision);
            let id = luid(desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart);
            found.push((pci, known, Gpu {
                name: String::from_utf16_lossy(&desc.Description[..len]).trim().to_string(),
                vendor: GpuVendor::from_pci_id(desc.VendorId),
                kind,
                dedicated_memory_bytes: desc.DedicatedVideoMemory as u64,
                shared_memory_bytes: desc.SharedSystemMemory as u64,
                driver_version: driver,
                luid: Some(id),
                dedicated_used_bytes: usage.iter().find(|(l, _)| *l == id).map(|(_, b)| *b),
            }));
        }
        // DXGI can list one card twice (seen with an RTX 5080): once under the LUID DXCore knows, once under another one.
        // An adapter DXCore does not know is the same card when DXCore knows one with the same PCI ids.
        let gpus = found
            .iter()
            .filter(|(pci, known, _)| known.is_some() || !found.iter().any(|(p, k, _)| p == pci && k.is_some()))
            .map(|(_, _, g)| g.clone())
            .collect();
        Ok(gpus)
    }
}

#[cfg(test)]
mod tests {
    use super::driver_version;

    #[test]
    fn driver_version_parts() {
        // 32.0.15.8180 as DXGI returns it.
        let v: i64 = (32 << 48) | (15 << 16) | 8180;
        assert_eq!(driver_version(v), "32.0.15.8180");
        assert_eq!(driver_version(0), "0.0.0.0");
    }
}
