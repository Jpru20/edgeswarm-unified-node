//! Native readings only. Missing or ambiguous measurements disable pooling.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) fn budget(acc: &str, ram: u64, total: u64, cpus: usize) -> Option<(u64, u64, u64)> {
    use std::{
        os::windows::process::CommandExt,
        path::PathBuf,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };
    if acc == "cpu" && cpus >= 4 {
        // Windows reports a firmware/power-policy cap in MHz. Treat a reduced
        // maximum as pressure. This does not pretend to measure a die temperature.
        #[repr(C)]
        #[derive(Default, Clone, Copy)]
        struct Power {
            number: u32,
            max: u32,
            current: u32,
            limit: u32,
            max_idle: u32,
            idle: u32,
        }
        #[link(name = "powrprof")]
        extern "system" {
            fn CallNtPowerInformation(
                kind: i32,
                input: *const u8,
                input_len: u32,
                out: *mut Power,
                len: u32,
            ) -> i32;
        }
        let mut system = sysinfo::System::new();
        system.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
        let n = system.cpus().len();
        if n == 0 || n > 256 {
            return None;
        }
        let mut rows = vec![Power::default(); n];
        // SAFETY: ProcessorInformation (11) has no input and fills a sized
        // array of PROCESSOR_POWER_INFORMATION for the active logical CPUs.
        let code = unsafe {
            CallNtPowerInformation(
                11,
                std::ptr::null(),
                0,
                rows.as_mut_ptr(),
                std::mem::size_of_val(rows.as_slice()) as u32,
            )
        };
        if code != 0 || rows.iter().any(|p| p.max == 0 || p.limit < p.max) {
            return None;
        }
        return Some((ram, total, 0));
    }
    if !matches!(acc, "cuda" | "vulkan") {
        return None;
    }
    // Avoid PATH (which can include a model or worker directory).
    let mut buf = [0u16; 512];
    let len =
        unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) }
            as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let exe = PathBuf::from(String::from_utf16(&buf[..len]).ok()?).join("nvidia-smi.exe");
    if !exe.is_file() {
        return None;
    }
    if acc == "vulkan" && !single_nvidia_adapter() {
        return None;
    }
    let mut child = Command::new(exe)
        .args([
            "--query-gpu=memory.free,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ])
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                thread::sleep(Duration::from_millis(15))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let bytes = child.wait_with_output().ok()?.stdout;
    super::fit::gpu_row_v191(std::str::from_utf8(&bytes).ok()?)
}
#[cfg(all(windows, target_arch = "x86_64"))]
fn single_nvidia_adapter() -> bool {
    use windows::Win32::Graphics::Dxgi::*;
    // SAFETY: owned DXGI interfaces. Never attribute NVIDIA memory to an
    // integrated adapter on a hybrid laptop.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return false;
        };
        let mut found = false;
        for i in 0..64 {
            let adapter = match factory.EnumAdapters1(i) {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => return found,
                Err(_) => return false,
            };
            let Ok(desc) = adapter.GetDesc1() else {
                return false;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            if found || desc.VendorId != 0x10de || desc.DedicatedVideoMemory == 0 {
                return false;
            }
            found = true;
        }
    }
    false
}
#[cfg(not(any(
    all(windows, target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
)))]
pub(super) fn budget(_: &str, _: u64, _: u64, _: usize) -> Option<(u64, u64, u64)> {
    None
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) fn budget(acc: &str, ram: u64, total: u64, cpus: usize) -> Option<(u64, u64, u64)> {
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};
    if !matches!(acc, "metal" | "cpu") || cpus < 4 {
        return None;
    }
    // NSProcessInfo returns an enum, never convert thermal states to Celsius.
    // Unknown/fair/serious/critical states withhold extra concurrency.
    if NSProcessInfo::processInfo().thermalState() != NSProcessInfoThermalState::Nominal {
        return None;
    }
    // A single unified memory budget with extra headroom for the compositor.
    Some((ram.saturating_sub(1024), total, 0))
}

#[cfg(any(
    all(windows, target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
#[test]
#[ignore = "read-only hardware sample, no workloads or eligibility"]
fn native_resource_sample_v191() {
    let hw = crate::adapters::detect_acceleration();
    std::println!("HARDWARE_SAMPLE_ONLY=YES DETECTED_BACKEND={}", hw.backend);
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    let ram = system.total_memory() >> 20;
    let available = crate::core::hardware::available_memory_v191(&system) >> 20;
    assert!(ram > 0 && available <= ram);
    std::println!("HOST_RAM_MIB={ram} HOST_AVAILABLE_MIB={available}");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let limit = crate::adapters::metal_limit_mib();
        let thermal = objc2_foundation::NSProcessInfo::processInfo().thermalState();
        std::println!("METAL_WORKING_SET_MIB={limit:?} THERMAL_STATE={thermal:?}");
        assert_eq!(
            hw.backend, "metal",
            "native Metal device required for this check"
        );
        assert!(limit.is_some() && hw.vram_bytes.is_none());
    }
    let modes: &[&str] = if cfg!(windows) {
        &["cpu", "cuda", "vulkan"]
    } else {
        &["cpu", "metal"]
    };
    for &mode in modes {
        match super::fit::Resources::read(mode) {
            Some(r) => {
                assert!(r.free <= r.total && r.ram <= r.ram_total);
                let thermal = if matches!(mode, "cuda" | "vulkan") {
                    format!("{}C", r.heat)
                } else {
                    "os_policy".into()
                };
                std::println!(
                    "RESOURCE_MODE={mode} FREE_MIB={} TOTAL_MIB={} THERMAL={thermal} HEADROOM={}",
                    r.free,
                    r.total,
                    r.safe(false)
                );
            }
            None => std::println!("RESOURCE_MODE={mode} UNAVAILABLE_OR_PRESSURE=YES"),
        }
    }
}
