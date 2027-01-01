//! Hardware eligibility is a recommendation hint. A signed profile and the
//! controlled worker's own qualification are still required for activation.
use super::engine_profile_v190::EngineProfileV190;

const GIB: u64 = 1 << 30;
const FP4_ID: &str = "gizinfer:qwen4-35b-a3b-nv4";
const CB3_ID: &str = "gizinfer:qwen4-35b-a3b-cb3";
pub(crate) const EXE: &str = ".giz/bin/giz.exe";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Variant {
    Fp4,
    Cb3,
}

impl Variant {
    fn id(self) -> &'static str {
        match self {
            Self::Fp4 => FP4_ID,
            Self::Cb3 => CB3_ID,
        }
    }
    fn quantization(self) -> &'static str {
        match self {
            Self::Fp4 => "fp4",
            Self::Cb3 => "cb3",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Card {
    installed: u64,
    dedicated: u64,
    available: u64,
    name: String,
    backend: &'static str,
}

impl Card {
    fn variant(&self) -> Option<Variant> {
        if self.name.trim().is_empty() || !matches!(self.backend, "cuda" | "hip") {
            return None;
        }
        if self.installed >= 32 * GIB && self.dedicated >= 8 * GIB {
            Some(Variant::Fp4)
        } else if self.installed >= 16 * GIB && self.dedicated >= 12 * GIB {
            Some(Variant::Cb3)
        } else {
            None
        }
    }

    pub(crate) fn hint(&self) -> Option<serde_json::Value> {
        let v = self.variant()?;
        Some(serde_json::json!({
            "modelId":v.id(), "quantization":v.quantization(),
            "acceleration":self.backend, "gpuName":self.name,
            "installedRamBytes":self.installed, "dedicatedVramBytes":self.dedicated, "availableVramBytes":self.available
        }))
    }

    pub(crate) fn matches(&self, p: &EngineProfileV190) -> bool {
        p.platform == "windows"
            && p.architecture == "x64"
            && p.engine == "gizinfer"
            && p.approved_gpu_name.as_deref() == Some(self.name.as_str())
            && p.acceleration.as_deref() == Some(self.backend)
            && self.variant().is_some_and(|v| v.id() == p.selected_model)
    }

    pub(crate) fn require(&self, p: &EngineProfileV190, free_ram: u64) -> Result<(), String> {
        p.require_production_v190()?;
        if !self.matches(p) {
            return Err("engine_gpu_profile_mismatch".into());
        }
        if free_ram < p.min_available_ram_bytes {
            return Err("engine_profile_insufficient_ram".into());
        }
        if self.available < p.min_available_vram_bytes {
            return Err("engine_profile_insufficient_vram".into());
        }
        Ok(())
    }
}

pub(crate) fn safe_windows_path(path: &str) -> bool {
    path.split('/').all(|part| {
        let upper = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        !part.ends_with('.')
            && !matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            && !(upper.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.as_bytes()[3].is_ascii_digit())
    })
}

pub(crate) fn validate_profile(p: &EngineProfileV190) -> bool {
    let identity = matches!(
        (p.selected_model.as_str(), p.quantization.as_str()),
        (FP4_ID, "fp4" | "nv4" | "nvfp4") | (CB3_ID, "cb3")
    );
    identity
        && p.engine == "gizinfer"
        && p.architecture == "x64"
        && p.platform == "windows"
        && matches!(p.acceleration.as_deref(), Some("cuda" | "hip"))
        && p.approved_gpu_name
            .as_ref()
            .is_some_and(|s| !s.trim().is_empty())
        && p.capability == "Neural-Inference-30B"
        && p.model_path == "model"
        && p.runtime_files.iter().all(|f| f.path.starts_with(".giz/"))
        && p.model_files.iter().all(|f| f.path.starts_with("model/"))
        && ["model/model.safetensors", "model/ngrams.safetensors"]
            .iter()
            .all(|path| p.model_files.iter().any(|f| f.path == *path))
}

fn backend(vendor: u32, software: bool, uma: bool) -> Option<&'static str> {
    if software || uma {
        return None;
    }
    match vendor {
        0x10de => Some("cuda"),
        0x1002 => Some("hip"),
        _ => None,
    }
}

// Win32_VideoController.AdapterRAM is 32-bit and shared memory on an APU is
// not dedicated VRAM. Check physical DIMMs and each physical GPU independently.
#[cfg(windows)]
pub(crate) fn detect() -> Option<Card> {
    use windows::{
        core::Interface,
        Win32::{
            Graphics::{Direct3D::D3D_FEATURE_LEVEL_11_0, Direct3D12::*, Dxgi::*},
            System::SystemInformation::GetPhysicallyInstalledSystemMemory,
        },
    };
    if !cfg!(target_arch = "x86_64") {
        return None;
    }
    // SAFETY: All out-pointers refer to initialized, correctly sized structures.
    // windows-rs owns the COM references until we finish querying the adapter.
    unsafe {
        let mut kb = 0;
        GetPhysicallyInstalledSystemMemory(&mut kb).ok()?;
        let installed = kb.checked_mul(1024)?;
        if installed < 16 * GIB {
            return None;
        }
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut card = None;
        for i in 0.. {
            let adapter = match factory.EnumAdapters1(i) {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => return None,
            };
            let desc = adapter.GetDesc1().ok()?;
            if !matches!(desc.VendorId, 0x10de | 0x1002)
                || (desc.DedicatedVideoMemory as u64) < 8 * GIB
            {
                continue;
            }
            let flags = DXGI_ADAPTER_FLAG_SOFTWARE.0 | DXGI_ADAPTER_FLAG_REMOTE.0;
            let software_or_remote = desc.Flags & flags as u32 != 0;
            if software_or_remote {
                continue;
            }
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
            let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
            device?
                .CheckFeatureSupport(
                    D3D12_FEATURE_ARCHITECTURE1,
                    (&raw mut arch).cast(),
                    std::mem::size_of_val(&arch) as u32,
                )
                .ok()?;
            let Some(backend) = backend(desc.VendorId, software_or_remote, arch.UMA.as_bool())
            else {
                continue;
            };
            // Choose one physical adapter by dedicated capacity. The runtime
            // must confirm the unique name and backend before we use its index.
            if card
                .as_ref()
                .is_some_and(|c: &Card| c.dedicated >= desc.DedicatedVideoMemory as u64)
            {
                continue;
            }
            let gpu: IDXGIAdapter3 = adapter.cast().ok()?;
            let mut memory = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            gpu.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut memory)
                .ok()?;
            let end = desc.Description.iter().position(|&x| x == 0)?;
            let name = String::from_utf16(&desc.Description[..end])
                .ok()?
                .trim()
                .to_owned();
            let dedicated = desc.DedicatedVideoMemory as u64;
            card = Some(Card {
                installed,
                dedicated,
                available: memory
                    .Budget
                    .saturating_sub(memory.CurrentUsage)
                    .min(dedicated),
                name,
                backend,
            });
        }
        card.filter(|c| c.variant().is_some())
    }
}

use super::multi_runtime_v1::{self, CandidateModel, Engine, LaunchInputs, LaunchPlan};

fn device_index(list: &str, p: &EngineProfileV190) -> Result<String, String> {
    let mut found = None;
    for line in list.lines() {
        let Some((id, rest)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        if !id
            .strip_prefix("gpu:")
            .is_some_and(|s| s.parse::<u16>().is_ok_and(|n| n.to_string() == s))
        {
            continue;
        }
        let Some((api, desc)) = rest.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let Some((name, mem)) = desc.trim().rsplit_once(" (") else {
            continue;
        };
        if p.approved_gpu_name.as_deref() != Some(name) || p.acceleration.as_deref() != Some(api) {
            continue;
        }
        let free = mem
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|f| f.is_finite() && *f >= 0.0 && mem.ends_with("GiB free)"))
            .ok_or("giz_free_memory_unknown")?;
        if free * (GIB as f64) < p.min_available_vram_bytes as f64 {
            return Err("engine_profile_insufficient_vram".into());
        }
        if found.replace(id.to_owned()).is_some() {
            return Err("giz_ambiguous_device".into());
        }
    }
    found.ok_or_else(|| "giz_device_not_found".into())
}

pub(crate) fn launch(
    inputs: LaunchInputs,
    p: &EngineProfileV190,
    port: u16,
    threads: u32,
) -> Result<LaunchPlan, String> {
    use std::ffi::OsString;
    p.require_production_v190()?;
    let CandidateModel::GizInfer { directory } = inputs.model else {
        return Err("windows_engine_invalid".into());
    };
    if p.platform != "windows"
        || !inputs.home.is_absolute()
        || inputs.executable != inputs.home.join(EXE)
        || directory != inputs.home.join(&p.model_path)
        || port < 1024
        || matches!(port, 18081 | 18082)
        || !(1..=64).contains(&threads)
    {
        return Err("windows_engine_launch_invalid".into());
    }
    let mut model = OsString::from("giztest=");
    model.push(directory);
    let args = vec![
        "serve".into(),
        model,
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string().into(),
        "--slots".into(),
        "1".into(),
        "--context".into(),
        p.context_tokens.to_string().into(),
        "--drafts".into(),
        "0".into(),
        "--kv".into(),
        "4".into(),
        "--rows".into(),
        "512".into(),
        "--prefix".into(),
        "off".into(),
        "--no-vision".into(),
    ];
    Ok(LaunchPlan {
        executable: inputs.executable,
        cwd: inputs.home,
        args,
        env: vec![],
        port,
        protocol: multi_runtime_v1::protocol(Engine::GizInfer),
    })
}

fn gpu_ready(line: &str, port: u16, device: &str, backend: &str, ctx: u32) -> bool {
    let Some(index) = device.strip_prefix("gpu:") else {
        return false;
    };
    [
        device.to_owned(),
        format!("{backend}:{index}"),
        if index == "0" {
            backend.into()
        } else {
            device.into()
        },
    ]
    .iter()
    .any(|d| {
        line.contains(&format!(
            "giztest [{d}]: ready at http://127.0.0.1:{port}/v1 "
        ))
    }) && line.contains(" 1 slot,")
        && line.contains(&format!("each chat up to {ctx} positions"))
        && line
            .split_whitespace()
            .any(|s| s.trim_end_matches(',') == "kv=4")
}

#[cfg(windows)]
pub(crate) mod native {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader, Read},
        os::windows::{
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
        path::PathBuf,
        process::{Child, Command, Stdio},
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::System::JobObjects::*;

    // Own just this runtime and its descendants. No PID searches or global kills.
    pub(crate) fn own(child: &mut Child) -> Result<OwnedHandle, String> {
        let result = unsafe {
            // SAFETY: the job is unnamed and initially unowned. The child
            // handle is borrowed and OwnedHandle closes the job exactly once.
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                None
            } else {
                let job = OwnedHandle::from_raw_handle(raw);
                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let bound = SetInformationJobObject(
                    raw,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    std::mem::size_of_val(&limits) as u32,
                ) != 0
                    && AssignProcessToJobObject(raw, child.as_raw_handle()) != 0;
                bound.then_some(job)
            }
        };
        result.ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            "windows_giz_job_failed".to_owned()
        })
    }

    pub(crate) struct Workspace(pub PathBuf);
    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn prepare(
        plan: &mut LaunchPlan,
        p: &EngineProfileV190,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(Workspace, String), String> {
        let home = plan
            .cwd
            .parent()
            .ok_or("engine_workspace_missing")?
            .join(format!("session-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&home).map_err(|_| "windows_giz_workspace_failed")?;
        let ws = Workspace(home.clone());
        let root = std::env::var_os("SystemRoot").ok_or("windows_system_root_missing")?;
        let install = plan.cwd.join(".giz");
        let path =
            std::env::join_paths([install.join("bin"), PathBuf::from(&root).join("System32")])
                .map_err(|_| "windows_giz_path_failed")?;
        for key in [
            "HOME",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "LOCALAPPDATA",
            "APPDATA",
        ] {
            plan.env.push((key.into(), home.clone().into_os_string()));
        }
        plan.env.extend([
            ("SystemRoot".into(), root),
            ("PATH".into(), path),
            ("GIZ_INSTALL".into(), install.into_os_string()),
            ("GIZ_NO_UPDATE_CHECK".into(), "1".into()),
            ("GIZ_OFFLINE".into(), "1".into()),
            ("NO_COLOR".into(), "1".into()),
        ]);
        plan.cwd = home;
        check()?;
        let out = plan.cwd.join("devices.txt");
        let file = fs::File::create_new(&out).map_err(|_| "windows_giz_probe_file")?;
        let mut probe = Command::new(&plan.executable)
            .creation_flags(0x08000000)
            .args(["llm", "devices"])
            .current_dir(&plan.cwd)
            .env_clear()
            .envs(plan.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(file.try_clone().map_err(|_| "windows_giz_probe_io")?)
            .stderr(file)
            .spawn()
            .map_err(|_| "windows_giz_device_probe_failed")?;
        let job = own(&mut probe)?;
        let until = Instant::now() + Duration::from_secs(45);
        loop {
            check()?;
            if let Some(s) = probe.try_wait().map_err(|_| "windows_giz_device_status")? {
                if !s.success() {
                    return Err("windows_giz_devices_failed".into());
                }
                break;
            }
            if Instant::now() >= until {
                return Err("windows_giz_devices_timeout".into());
            }
            thread::sleep(Duration::from_millis(100));
        }
        drop(job);
        let mut list = String::new();
        fs::File::open(out)
            .map_err(|_| "windows_giz_device_list")?
            .take(65536)
            .read_to_string(&mut list)
            .map_err(|_| "windows_giz_device_list")?;
        let device = device_index(&list, p)?;
        plan.args.extend(["--device".into(), device.clone().into()]);
        Ok((ws, device))
    }

    // Only keep a boolean for startup evidence. Drain both pipes so the engine
    // can never block on a full log pipe. Never persist prompts or replies.
    pub(crate) fn readiness(
        child: &mut Child,
        port: u16,
        device: &str,
        backend: &str,
        ctx: u32,
    ) -> mpsc::Receiver<bool> {
        let (tx, rx) = mpsc::channel();
        let observe = |r: Box<dyn Read + Send>| {
            let tx = tx.clone();
            let (device, backend) = (device.to_owned(), backend.to_owned());
            thread::spawn(move || {
                let mut input = BufReader::new(r);
                for line in (&mut input).take(1024 * 1024).lines().map_while(Result::ok) {
                    let lower = line.to_ascii_lowercase();
                    if [
                        "fallback to cpu",
                        "falling back to cpu",
                        "using cpu backend",
                        "cpu fallback",
                    ]
                    .iter()
                    .any(|needle| lower.contains(needle))
                    {
                        let _ = tx.send(false);
                        break;
                    }
                    if line.contains("giztest [") && line.contains("ready at ") {
                        let _ = tx.send(gpu_ready(&line, port, &device, &backend, ctx));
                        break;
                    }
                }
                drop(tx);
                let _ = std::io::copy(&mut input, &mut std::io::sink());
            });
        };
        if let Some(r) = child.stdout.take() {
            observe(Box::new(r));
        }
        if let Some(r) = child.stderr.take() {
            observe(Box::new(r));
        }
        rx
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    fn card(ram: u64, vram: u64) -> Card {
        Card {
            installed: ram * GIB,
            dedicated: vram * GIB,
            available: vram * GIB,
            name: "NVIDIA GeForce RTX Test".to_string(),
            backend: "cuda",
        }
    }
    pub(crate) fn profile(v: Variant) -> EngineProfileV190 {
        let artifact = |path: &str, executable: bool| {
            json!({
                "path":path,"bytes":42,"sha256":"a".repeat(64),"executable":executable
            })
        };
        serde_json::from_value(json!({
            "profileId":"win-test","engine":"gizinfer","platform":"windows","architecture":"x64",
            "productionCertified":true,"approvedGpuName":"NVIDIA GeForce RTX Test","acceleration":"cuda",
            "selectedModel":v.id(),"artifactId":"test","capability":"Neural-Inference-30B",
            "quantization":v.quantization(),"contextTokens":8192,"maxOutputTokens":512,
            "minAvailableRamBytes":10*GIB,"minAvailableVramBytes":6*GIB,
            "runtimeFiles":[artifact(EXE,true)],"modelPath":"model",
            "modelFiles":[artifact("model/model.safetensors",false),artifact("model/ngrams.safetensors",false)]
        })).unwrap()
    }

    #[test]
    fn windows_35b_boundaries_and_preference() {
        use Variant::*;
        for (ram, vram, expected) in [
            (32, 8, Some(Fp4)),
            (32, 12, Some(Fp4)),
            (128, 96, Some(Fp4)),
            (16, 12, Some(Cb3)),
            (24, 16, Some(Cb3)),
            (31, 12, Some(Cb3)),
            (16, 8, None),
            (31, 8, None),
            (15, 24, None),
            (64, 6, None),
            (16, 0, None),
        ] {
            let c = card(ram, vram);
            assert_eq!(c.variant(), expected, "{ram}/{vram}");
            assert_eq!(
                c.hint().map(|h| h["modelId"].clone()),
                expected.map(|v| json!(v.id()))
            );
        }
        for (ram, vram) in [(32, 8), (16, 12)] {
            let mut c = card(ram, vram);
            c.installed -= 1;
            assert_eq!(c.variant(), None);
            let mut c = card(ram, vram);
            c.dedicated -= 1;
            assert_eq!(c.variant(), None);
        }
    }

    #[test]
    fn windows_dedicated_memory_only() {
        assert_eq!(backend(0x10de, false, false), Some("cuda"));
        assert_eq!(backend(0x1002, false, false), Some("hip"));
        assert_eq!(backend(0x1002, false, true), None);
        assert_eq!(backend(0x10de, true, false), None);
        assert_eq!(backend(0, false, false), None);
        let mut c = card(32, 16);
        c.backend = "cpu";
        assert!(c.hint().is_none());
        c.backend = "hip";
        c.name.clear();
        assert!(c.hint().is_none());
    }

    #[test]
    fn windows_35b_capacity_never_grants_approval() {
        let mut p = profile(Variant::Fp4);
        let mut c = card(32, 8);
        assert!(c.require(&p, 10 * GIB).is_ok());
        assert!(c.require(&p, 10 * GIB - 1).is_err());
        c.available = 6 * GIB - 1;
        assert!(c.require(&p, 16 * GIB).is_err());
        c.available = 6 * GIB;
        assert!(c.require(&p, 16 * GIB).is_ok());
        assert!(!card(16, 12).matches(&p));
        assert!(!card(32, 12).matches(&profile(Variant::Cb3)));
        p.production_certified = false;
        assert!(c.require(&p, 32 * GIB).is_err());
        p.production_certified = true;
        p.approved_gpu_name = Some("other".into());
        assert!(c.require(&p, 32 * GIB).is_err());
        p.approved_gpu_name = Some(c.name.clone());
        p.acceleration = Some("hip".into());
        assert!(c.require(&p, 32 * GIB).is_err());
        c.backend = "hip";
        assert!(c.require(&p, 32 * GIB).is_ok());
    }

    #[test]
    fn windows_35b_signed_identity_and_paths() {
        for v in [Variant::Fp4, Variant::Cb3] {
            let p = profile(v);
            assert_eq!(p.validate(), Ok(Engine::GizInfer));
            assert_eq!(p.launcher(), EXE);
            assert_eq!(p.tier_v190(), Ok(5));
            for (key, value) in [
                ("architecture", "arm64"),
                ("platform", "linux"),
                ("engine", "zinc"),
                ("selectedModel", "qwen3.6:35b-a3b"),
                ("quantization", "fp8"),
                ("acceleration", "vulkan"),
                ("capability", "Neural-Inference-14B"),
            ] {
                let mut j = json!(p);
                j[key] = json!(value);
                let bad: EngineProfileV190 = serde_json::from_value(j).unwrap();
                assert!(bad.validate().is_err(), "{key}");
            }
            for bad in [
                "model/MODEL.safetensors",
                "model/aux.txt",
                "model/nul",
                "model/com1.dll",
                "model/../win",
                "model/name.",
            ] {
                let mut q = p.clone();
                let mut extra = q.model_files[0].clone();
                extra.path = bad.to_owned();
                q.model_files.push(extra);
                assert!(q.validate().is_err(), "{bad}");
            }
            let mut bad = p.clone();
            bad.runtime_files[0].path = ".giz/bin/giz".into();
            assert!(bad.validate().is_err());
            let mut bad = p;
            bad.model_files.pop();
            assert!(bad.validate().is_err());
        }
    }

    #[test]
    fn windows_35b_device_mapping_and_gpu_evidence() {
        let p = profile(Variant::Cb3);
        let list="gpu:0 hip AMD Radeon(TM) 680M (7.0 of 7.1 GiB free)\ngpu:1 cuda NVIDIA GeForce RTX Test (9.1 of 12.0 GiB free)\ncpu cpu Host";
        assert_eq!(device_index(list, &p).unwrap(), "gpu:1");
        for bad in [
            list.replace("9.1", "5.0"),
            list.replace("cuda", "hip"),
            list.replace("RTX", "other"),
            list.replace("9.1", "NaN"),
            format!("{list}\n{list}"),
        ] {
            assert!(device_index(&bad, &p).is_err());
        }
        let line="giztest [gpu:1]: ready at http://127.0.0.1:2345/v1 in 30 s, 1 slot, each chat up to 8192 positions, sharing one KV pool of 8192 positions, kv=4";
        assert!(gpu_ready(line, 2345, "gpu:1", "cuda", 8192));
        for bad in [
            line.replace("gpu:1", "cpu"),
            line.replace("gpu:1", "gpu:0"),
            line.replace("8192", "4096"),
            line.replace("kv=4", "kv=16"),
            line.replace("2345", "2346"),
        ] {
            assert!(!gpu_ready(&bad, 2345, "gpu:1", "cuda", 8192));
        }
    }

    #[test]
    fn windows_35b_launch_uses_verified_path_and_single_slot() {
        let home = std::env::temp_dir().join("test path");
        let inputs = LaunchInputs {
            executable: home.join(EXE),
            model: CandidateModel::GizInfer {
                directory: home.join("model"),
            },
            home,
        };
        let mut p = profile(Variant::Fp4);
        let plan = launch(inputs.clone(), &p, 54321, 4).unwrap();
        for (key, value) in [
            ("--host", "127.0.0.1"),
            ("--context", "8192"),
            ("--port", "54321"),
            ("--slots", "1"),
            ("--kv", "4"),
        ] {
            assert!(plan.args.windows(2).any(|a| a[0] == key && a[1] == value));
        }
        assert!(!plan.args.iter().any(|a| a == "--whole" || a == "--reserve"));
        assert!(launch(inputs.clone(), &p, 18081, 4).is_err());
        p.production_certified = false;
        assert!(launch(inputs, &p, 54321, 4).is_err());
    }
}
