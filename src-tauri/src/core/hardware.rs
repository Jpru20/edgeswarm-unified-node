use serde::Serialize;
use sysinfo::System;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareInfo {
    pub logical_cpu_count: usize,
    pub physical_cpu_count: Option<usize>,
    pub cpu_brand: String,
    pub cpu_vendor: String,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
}

// sysinfo 0.39 on Darwin includes active pages in available_memory.
// Cap the estimate using the same sample's non-purgeable, wired and
// compressed usage. Do not combine unified RAM with a second VRAM pool.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn apple_headroom(total: u64, available: u64, used: u64) -> u64 {
    if used == 0 || available > total {
        return 0;
    }
    available.min(total.saturating_sub(used))
}

pub fn available_memory_v191(system: &System) -> u64 {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        apple_headroom(
            system.total_memory(),
            system.available_memory(),
            system.used_memory(),
        )
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    system.available_memory()
}

impl HardwareInfo {
    pub fn detect() -> Self {
        let system = System::new_all();

        let fallback_logical = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1);

        let logical_cpu_count = if system.cpus().is_empty() {
            fallback_logical
        } else {
            system.cpus().len()
        };

        let cpu_brand = system
            .cpus()
            .first()
            .map(|cpu| cpu.brand().trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "unknown".to_string());

        let cpu_vendor = system
            .cpus()
            .first()
            .map(|cpu| cpu.vendor_id().trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "unknown".to_string());

        Self {
            logical_cpu_count,
            physical_cpu_count: System::physical_core_count(),
            cpu_brand,
            cpu_vendor,
            total_memory_bytes: system.total_memory(),
            available_memory_bytes: available_memory_v191(&system),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccelerationInfo {
    pub backend: String,
    pub device_name: Option<String>,
    pub vram_bytes: Option<u64>,
    pub available: bool,
    pub detection_status: String,
}

#[test]
fn apple_active_pages_are_not_all_spare_ram() {
    // All values here use MiB. The production calculation works in bytes.
    assert_eq!(apple_headroom(16384, 12500, 11500), 4884);
    assert_eq!(apple_headroom(16384, 3000, 11500), 3000);
    for (available, used) in [(0, 5000), (99999, 5000), (5000, 0), (5000, 16385)] {
        assert_eq!(apple_headroom(16384, available, used), 0);
    }
}

// Pool admission requires nominal thermals. The ordinary Mac dispatcher
// can continue at fair, but holds fresh work on serious/critical heat or
// low RAM. A missing sample cannot clear an existing hold.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn apple_hold(total: u64, headroom: u64, hot: bool, held: bool) -> bool {
    if hot {
        return true;
    }
    if total == 0 || headroom > total {
        return held;
    }
    let reserve = (total / 8).max(2048 << 20);
    headroom < reserve + if held { 512 << 20 } else { 0 }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn apple_admission_paused_v191(held: bool) -> bool {
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState as Thermal};
    let mut system = System::new();
    system.refresh_memory();
    let thermal = NSProcessInfo::processInfo().thermalState();
    let hot = thermal == Thermal::Serious || thermal == Thermal::Critical;
    let total = system.total_memory();
    let valid = system.used_memory() > 0 && system.available_memory() <= total;
    apple_hold(
        if valid { total } else { 0 },
        available_memory_v191(&system),
        hot,
        held,
    )
}

#[test]
fn mac_admission_stops_for_pressure_and_waits_for_recovery() {
    let ram = 16384u64 << 20;
    assert!(!apple_hold(ram, 2048 << 20, false, false));
    assert!(apple_hold(ram, 2047 << 20, false, false));
    assert!(apple_hold(ram, 2559 << 20, false, true));
    assert!(!apple_hold(ram, 2560 << 20, false, true));
    assert!(apple_hold(ram, 6144 << 20, true, false));
    assert!(apple_hold(0, 0, false, true));
    assert!(!apple_hold(0, 0, false, false));
    assert!(apple_hold(65536 << 20, 8191 << 20, false, false));
}
