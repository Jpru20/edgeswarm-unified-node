//! Offline comparison of a saved single-model certificate against this build.
//! No sign-in, service loop, provider work, capacity writes or update checks.
use edgeswarm_unified_node_lib::core::{
    capacity_policy::CapacityPolicy,
    certification_runner::{CertificationRunReport, CertificationRunner},
    certification_workload::{bind_neural_realworld_pack_v1, built_in_neural_realworld_v1},
    hardware::available_memory_v191,
    per_model_state::local_comparison_v191,
    real_capacity_certification::certification_max_concurrency_v1,
};
use edgeswarm_unified_node_lib::runtime::{
    llama_cpp::LlamaCppHttpExecutor, llama_process::ManagedLlamaProcess,
};
use reqwest::blocking::Client;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
use std::{
    env,
    io::Read,
    net::TcpListener,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

static CANCELLED: AtomicBool = AtomicBool::new(false);
const MIB: u64 = 1024 * 1024;

fn private_port() -> Result<u16, String> {
    for _ in 0..8 {
        let local = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
        let port = local.local_addr().map_err(|e| e.to_string())?.port();
        // Keep clear of the normal service, pool, and local test fixtures.
        if port >= 20000 {
            return Ok(port);
        }
    }
    Err("smoke_no_private_port".into())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use edgeswarm_unified_node_lib::core::mac_memory192::reserve;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn reserve(total: u64) -> u64 {
    (total / 8).max(2048 * MIB)
}

fn check_pause(p: &Path) -> Result<(), String> {
    let bytes = std::fs::read(p).map_err(|_| "smoke_node_state_missing")?;
    let state: Value = serde_json::from_slice(&bytes).map_err(|_| "smoke_node_state_invalid")?;
    if state["desiredState"] != "user_stopped" {
        return Err("smoke_installed_node_resumed".into());
    }
    Ok(())
}

fn pressure(total: u64, available: u64) -> Result<(), String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState as Thermal};
        let heat = NSProcessInfo::processInfo().thermalState();
        if heat == Thermal::Serious || heat == Thermal::Critical {
            return Err("smoke_thermal_pressure".into());
        }
    }
    if available > total || available < reserve(total) {
        return Err("smoke_memory_pressure".into());
    }
    Ok(())
}

// Require positive layer counts and a matching device buffer. Device enumeration,
// a DLL, or requested GPU layers alone are not evidence of actual model placement.
fn offload(log: &str, backend: &str) -> Option<(u32, u32)> {
    let kind = match backend {
        "vulkan" => "Vulkan",
        "cuda" => "CUDA",
        "metal" => "Metal",
        _ => return None,
    };
    let mut counts = None;
    let mut buffer = false;
    for line in log.lines() {
        let Some((_, text)) = line.split_once("load_tensors:") else {
            continue;
        };
        let text = text.trim();
        if let Some(raw) = text
            .strip_prefix("offloaded ")
            .and_then(|v| v.strip_suffix(" layers to GPU"))
        {
            let (n, d) = raw.split_once('/')?;
            let n = n.parse::<u32>().ok()?;
            let d = d.parse::<u32>().ok()?;
            if n == 0 || n > d || counts.is_some() {
                return None;
            }
            counts = Some((n, d));
        }
        let Some((name, size)) = text.split_once("model buffer size") else {
            continue;
        };
        let name = name.trim();
        let standard = name
            .strip_prefix(kind)
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()));
        // The pinned Metal backend names its shared, mapped and private buffers
        // MTLn, MTLn_Mapped and MTLn_Private. Host buffers cannot prove offload.
        let apple = backend == "metal"
            && name.strip_prefix("MTL").is_some_and(|s| {
                let index = s
                    .strip_suffix("_Mapped")
                    .or_else(|| s.strip_suffix("_Private"))
                    .unwrap_or(s);
                !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit())
            });
        if !standard && !apple {
            continue;
        }
        let bytes = size
            .trim()
            .strip_prefix('=')
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse::<f64>().ok());
        buffer |= bytes.is_some_and(|v| v.is_finite() && v > 0.0);
    }
    counts.filter(|_| buffer)
}

// Count forward progress for the SAME slot and task in two successive
// intervals. Parallel HTTP submission alone is not simultaneous inference.
type Trace = BTreeMap<(u64, u64), u64>;
fn progress(value: &Value, layout: &[(u64, u32)]) -> Option<Trace> {
    let rows = value.as_array()?;
    if rows.len() != layout.len() {
        return None;
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut trace = Trace::new();
    for row in rows {
        let slot = row["id"].as_u64()?;
        let ctx = u32::try_from(row["n_ctx"].as_u64()?).ok()?;
        if !ids.insert(slot) || !layout.contains(&(slot, ctx)) {
            return None;
        }
        if !row["is_processing"].as_bool()? {
            continue;
        }
        let n = &row["next_token"];
        let count = n["n_decoded"]
            .as_u64()
            .or_else(|| n.as_array()?.iter().find_map(|x| x["n_decoded"].as_u64()))
            .or_else(|| row["n_decoded"].as_u64())?;
        trace.insert((slot, row["id_task"].as_u64()?), count);
    }
    Some(trace)
}
fn overlap(a: &Trace, b: &Trace, c: &Trace) -> usize {
    c.iter()
        .filter(|(k, n)| {
            b.get(*k)
                .is_some_and(|mid| mid < *n && a.get(*k).is_some_and(|old| old < mid))
        })
        .count()
}
fn room(total: u64, available: u64, weights: u64) -> Result<(), String> {
    pressure(total, available)?;
    if weights == 0 || available - reserve(total) < weights {
        return Err("insufficient_shared_ram_for_model_and_reserve".into());
    }
    Ok(())
}
fn check_expected(
    target: u16,
    layout: &[(u64, u32)],
    saved: Option<&[(u64, u32)]>,
) -> Result<(), String> {
    if target == 0 || layout.len() < usize::from(target) || saved.is_some_and(|s| s != layout) {
        return Err("saved_capacity_does_not_match_runtime_layout".into());
    }
    Ok(())
}
fn compare(
    report: &CertificationRunReport,
    target: u16,
    simultaneous: usize,
    backend_verified: bool,
) -> bool {
    target > 0
        && report.certified_concurrency == target
        && report.rejected_concurrency.is_none()
        && report.samples.len() == usize::from(target)
        && report.samples.iter().enumerate().all(|(i, s)| {
            usize::from(s.concurrency) == i + 1
                && s.task_results.len() == 6
                && s.successful_tasks == 6
                && s.failed_tasks == 0
                && s.valid_outputs == 6
                && !s.thermal_throttled
                && s.aggregate_tokens_per_second > 0.0
                && s.median_task_wall_time_ms > 0
                && s.task_results
                    .iter()
                    .all(|t| t.success && t.output_valid && t.output_tokens > 0)
        })
        && (target == 1 || simultaneous >= usize::from(target))
        && backend_verified
}

fn main() -> Result<(), String> {
    let model =
        env::var("EDGESWARM_SMOKE_MODEL_ID").map_err(|_| "smoke_model_identity_required")?;
    let path = PathBuf::from(env::var_os("EDGESWARM_MODEL_PATH").ok_or("model_path_required")?);
    let state = edgeswarm_unified_node_lib::core::desired_state::desired_state_path_v1();
    check_pause(&state)?;
    ctrlc::set_handler(|| CANCELLED.store(true, Ordering::Release)).map_err(|e| e.to_string())?;
    println!(
        "PRIVATE_LOCAL_COMPARISON={} MODEL={} NO_CERTIFICATE_WRITES=true",
        env!("CARGO_PKG_VERSION"),
        model
    );
    let backend = env::var("EDGESWARM_SMOKE_BACKEND").map_err(|_| "requested_backend_missing")?;
    if !matches!(backend.as_str(), "vulkan" | "cuda" | "metal" | "cpu") {
        return Err("unsupported_requested_backend".into());
    }
    let (mut config, prior) = local_comparison_v191(&path, &model, &backend)?;
    let target = prior
        .certified_concurrency
        .ok_or("saved_capacity_missing")?;
    if let Ok(expected) = env::var("EDGESWARM_SMOKE_EXPECT_CONCURRENCY") {
        if expected.parse::<u16>().ok() != Some(target) {
            return Err(format!(
                "prior_capacity_mismatch:saved={target},expected={expected}"
            ));
        }
    }
    println!("EXACT_CERTIFICATE=PASS MODEL={model} BACKEND={backend} SAVED_CONCURRENCY={target}");
    let fit = prior.native_fit_v1.as_ref();
    // Use the ordinary node's configuration unchanged, except for isolating
    // the listener. Preserve an exact fitted layout if the certificate has one.
    config.port = private_port()?;
    println!("SAVED_CONCURRENCY={target} BACKEND={} FITTED={} THREADS={} GPU_LAYERS={} RUNTIME_VERSION={}",
        prior.acceleration,fit.is_some(),config.threads,config.gpu_layers,prior.runtime_version);
    println!(
        "RUNTIME={} PRIVATE_PORT={}",
        config.executable.display(),
        config.port
    );
    let mut pack = built_in_neural_realworld_v1()?;
    bind_neural_realworld_pack_v1(&mut pack, &prior.capability)?;
    if pack.workloads.len() != 6 {
        return Err("unexpected_certification_pack".into());
    }
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let total = sys.total_memory();
    let start = available_memory_v191(&sys);
    let mut low = start;
    let weights = path.metadata().map_err(|e| e.to_string())?.len();
    println!(
        "HOST_AVAILABLE_BEFORE_MIB={} HOST_RESERVE_MIB={} MODEL_MIB={}",
        start / MIB,
        reserve(total) / MIB,
        weights.div_ceil(MIB)
    );
    room(total, start, weights)?;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let mut monitor = edgeswarm_unified_node_lib::core::mac_memory192::Monitor::new();
    let mut tick = Instant::now();
    let mut check = || -> Result<(), String> {
        if CANCELLED.load(Ordering::Acquire) {
            return Err("comparison_cancelled".into());
        }
        check_pause(&state)?;
        sys.refresh_memory();
        let now = available_memory_v191(&sys);
        low = low.min(now);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let d = monitor.sample(&sys);
            if d.held() {
                let reason = if d.reason == "thermal" { "smoke_thermal_pressure" }
                             else { "smoke_memory_pressure" };
                return Err(reason.into());
            }
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        pressure(total, now)?;
        if tick.elapsed() >= Duration::from_secs(4) {
            println!(
                "COMPARISON_ACTIVE=true AVAILABLE_MIB={} LOW_MIB={}",
                now / MIB,
                low / MIB
            );
            tick = Instant::now();
        }
        Ok(())
    };
    check()?;
    let (mut reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    // Only keep the beginning of startup output in memory. Drain the pipe even
    // after that bound so a verbose worker never blocks on a full pipe.
    let (send, recv) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if (&mut reader)
            .take(256 * 1024)
            .read_to_end(&mut bytes)
            .is_ok()
        {
            let _ = send.send(bytes);
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        }
    });
    let started = Instant::now();

    let mut runtime = ManagedLlamaProcess::start_smoke_v191(
        &config,
        fit.map(|f| f.minimum_per_slot),
        writer,
        &mut check,
    )?;
    println!(
        "LLAMA_MODEL_READY=true LOAD_MS={}",
        started.elapsed().as_millis()
    );
    check()?;
    let layout = runtime.smoke_slots_v191(&config)?;
    println!("OBSERVED_LAYOUT={layout:?} SAVED_CONCURRENCY={target}");
    check_expected(target, &layout, fit.map(|f| f.slots.as_slice()))?;
    let reported = u16::try_from(layout.len()).map_err(|_| "invalid_slot_count")?;
    if target > certification_max_concurrency_v1(reported) {
        return Err("capacity_exceeds_node_policy".into());
    }
    // Replay the standard six workloads per level, up to the saved level.
    // No promotion, fallback to fewer slots, certificate save, or heartbeat.
    let runner = CertificationRunner::new(CapacityPolicy {
        maximum_concurrency: target,
        ..Default::default()
    });
    let url = runtime.base_url().to_owned();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut executor =
        LlamaCppHttpExecutor::private_certification_v191(&url, &model, cancel.clone())?;
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(350))
        .build()
        .map_err(|e| e.to_string())?;
    let mut simultaneous = 0;
    let mut a = Trace::new();
    let mut b = Trace::new();
    check()?;
    let result = thread::scope(|scope| -> Result<CertificationRunReport, String> {
        let job = scope.spawn(|| runner.run(&pack, &mut executor));
        let mut abort = None;
        while !job.is_finished() {
            if let Err(e) = check() {
                abort = Some(e);
            } else if !matches!(runtime.observed_exit_v1(), Ok(None)) {
                abort = Some("comparison_worker_exited".into());
            }
            if abort.is_some() {
                cancel.store(true, Ordering::Release);
                runtime.stop_verified_v1()?;
                break;
            }
            let now = http
                .get(format!("{url}/slots"))
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json::<Value>())
                .ok()
                .and_then(|v| progress(&v, &layout))
                .unwrap_or_default();
            let n = overlap(&a, &b, &now);
            if n > simultaneous {
                simultaneous = n;
                println!("SIMULTANEOUS_DECODE_OBSERVED={n}");
            }
            a = b;
            b = now;
            thread::sleep(Duration::from_millis(100));
        }
        let result = job.join().map_err(|_| "comparison_thread_failed")?;
        if let Some(e) = abort {
            return Err(e);
        }
        check()?;
        if runtime.smoke_slots_v191(&config)? != layout {
            return Err("runtime_layout_changed".into());
        }
        check()?;
        result
    });
    runtime.stop_verified_v1()?;
    let logs = recv.recv_timeout(Duration::from_secs(2));
    let received = logs.is_ok();
    let bytes = logs.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    for field in ["n_ubatch","n_batch","n_ctx","n_ctx_per_seq","n_seq_max"] {
        let value = text.lines().filter_map(|line| {
            let (left, right) = line.split_once('=')?;
            if left.split_whitespace().last()? != field { return None; }
            right.split_whitespace().next()?.parse::<u64>().ok()
        }).last();
        if let Some(n) = value {
            println!("MAC_MEMORY_RUNTIME {field}={n}");
        }
    }
    let gpu = offload(&text, &prior.acceleration);
    if gpu.is_none() && prior.acceleration != "cpu" {
        // Report only counters, never child log lines, prompts, files or identifiers.
        let layers = text
            .lines()
            .filter(|l| l.contains("offloaded ") && l.contains("layers to GPU"))
            .count();
        let buffers = text
            .lines()
            .filter(|l| l.contains("model buffer size"))
            .count();
        println!("OFFLOAD_LOG_RECEIVED={received} BYTES={} CAP_REACHED={} LAYER_REPORTS={layers} BUFFER_REPORTS={buffers}",
            bytes.len(), bytes.len() == 256 * 1024);
    }
    println!(
        "LLAMA_SERVER_STOPPED=true LOW_MIB={} MAX_OBSERVED_SYSTEM_DROP_MIB={}",
        low / MIB,
        (start - low) / MIB
    );
    match gpu {
        Some((n, d)) => println!(
            "GPU_LAYER_OFFLOAD=OBSERVED BACKEND={} LAYERS={n}/{d}",
            prior.acceleration
        ),
        None if prior.acceleration == "cpu" => println!("CPU_RUNTIME_REQUESTED=true"),
        None => println!("GPU_LAYER_OFFLOAD=UNCONFIRMED"),
    }
    let report = result?;
    for s in &report.samples {
        println!(
            "LEVEL={} VALID={}/{} TPS={:.2} MEDIAN_MS={}",
            s.concurrency,
            s.valid_outputs,
            s.task_results.len(),
            s.aggregate_tokens_per_second,
            s.median_task_wall_time_ms
        );
    }
    let backend_verified = if prior.acceleration == "cpu" {
        config.gpu_layers == 0
    } else {
        gpu.is_some()
    };
    let pass = compare(&report, target, simultaneous, backend_verified);
    println!("SAVED_CONCURRENCY={target} MEASURED={} SIMULTANEOUS_DECODE={simultaneous} PRIVATE_PARITY_PASS={pass}",report.certified_concurrency);
    if !pass {
        return Err("saved_capacity_not_confirmed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reported_ram_samples_have_space_for_weights_and_reserve() {
        let total = 14_000 * MIB;
        let weights = 1_929_903_264;
        for free in [4455, 4763, 5127] {
            assert!(room(total, free * MIB, weights).is_ok());
        }
        assert!(room(total, reserve(total) + weights - 1, weights).is_err());
        assert!(pressure(total, 2048 * MIB - 1).is_err());
        assert!(pressure(total, total + 1).is_err());
        assert!(pressure(32768 * MIB, 4096 * MIB - 1).is_err());
    }
    #[test]
    fn one_model_does_not_imply_one_slot() {
        let slots = [(0, 4096), (1, 4096)];
        assert!(check_expected(2, &slots, None).is_ok());
        assert!(check_expected(2, &slots[..1], None).is_err());
        assert!(check_expected(2, &slots, Some(&[(0, 2048), (1, 4096)])).is_err());
        assert!(check_expected(0, &slots, None).is_err());
    }
    #[test]
    fn require_two_intervals_on_identical_tasks() {
        let a = Trace::from([((0, 21), 1), ((1, 22), 1)]);
        let b = Trace::from([((0, 21), 2), ((1, 22), 2)]);
        let c = Trace::from([((0, 21), 3), ((1, 22), 3)]);
        assert_eq!(overlap(&a, &b, &c), 2);
        assert_eq!(overlap(&a, &b, &b), 0);
        assert_eq!(
            overlap(&a, &b, &Trace::from([((0, 21), 3), ((1, 23), 3)])),
            1
        );
        assert_eq!(overlap(&a, &Trace::new(), &c), 0);
    }
    #[test]
    fn layout_and_progress_require_distinct_valid_slot_data() {
        let layout = [(0, 4096), (1, 4096)];
        let mut data = serde_json::json!([
            {"id":0,"n_ctx":4096,"is_processing":true,"id_task":25,"next_token":[{"n_decoded":3}]},
            {"id":1,"n_ctx":4096,"is_processing":true,"id_task":32,"next_token":{"n_decoded":7}}
        ]);
        assert_eq!(
            progress(&data, &layout),
            Some(Trace::from([((0, 25), 3), ((1, 32), 7)]))
        );
        data[1]["id"] = 0.into();
        assert_eq!(progress(&data, &layout), None);
        data[1]["id"] = 1.into();
        data[1]["n_ctx"] = 1024.into();
        assert_eq!(progress(&data, &layout), None);
    }
    #[test]
    fn private_port_avoids_the_provider() {
        assert!(private_port().unwrap() >= 20000);
    }
    #[test]
    fn trace_formatted_layer_counts_still_require_the_matching_device() {
        let prefix = "0.00.002.003 I load_tensors: ";
        let counts = format!("{prefix}offloaded 18/25 layers to GPU\r\n");
        let device = format!("{prefix}     Vulkan0 model buffer size =   123.40 MiB\r\n");
        let host = format!("{prefix} Vulkan_Host model buffer size =    10.00 MiB\r\n");
        assert_eq!(
            offload(&format!("{counts}{device}{host}"), "vulkan"),
            Some((18, 25))
        );
        for incomplete in [
            format!("{counts}{host}"),
            device.clone(),
            format!("{counts}{device}{counts}"),
            format!("{counts}{host}{device}").replace("Vulkan0", "CUDA0"),
        ] {
            assert_eq!(offload(&incomplete, "vulkan"), None);
        }
    }

    #[test]
    fn pinned_apple_metal_requires_explicit_layer_and_device_buffer_evidence() {
        let header = "load_tensors: offloaded 18/25 layers to GPU\n";
        for name in [
            "MTL0",
            "MTL0_Mapped",
            "MTL0_Private",
            "MTL1",
            "Metal",
            "Metal0",
        ] {
            let buffer = format!("load_tensors: {name} model buffer size = 56.0 MiB");
            let log = format!("{header}{buffer}");
            assert_eq!(offload(&log, "metal"), Some((18, 25)), "{name}");
            assert_eq!(offload(&buffer, "metal"), None);
            assert_eq!(offload(&log, "cuda"), None);
            assert_eq!(offload(&log, "vulkan"), None);
            assert_eq!(offload(&log.replace("56.0", "0.0"), "metal"), None);
            assert_eq!(offload(&log.replace("18/25", "0/25"), "metal"), None);
        }
        for name in [
            "MTL",
            "MTL0_Host",
            "MTL_Private",
            "MTL0_MappedX",
            "CPU_Mapped",
            "MTL0_Mapped_Private",
        ] {
            let log = format!("{header}load_tensors: {name} model buffer size = 56.0 MiB");
            assert_eq!(offload(&log, "metal"), None, "{name}");
        }
    }

    #[test]
    fn requires_positive_layer_and_buffer_evidence_for_same_backend() {
        let log="load_tensors: offloaded 18/25 layers to GPU\nload_tensors:      Vulkan0 model buffer size = 123.40 MiB";
        assert_eq!(offload(log, "vulkan"), Some((18, 25)));
        assert_eq!(
            offload(&log.replace("Vulkan0", "CUDA0"), "cuda"),
            Some((18, 25))
        );
        assert_eq!(
            offload(&log.replace("Vulkan0", "Metal"), "metal"),
            Some((18, 25))
        );
        for other in ["cpu", "cuda", "metal"] {
            assert_eq!(offload(log, other), None);
        }
        for (src, replacement) in [
            ("18/25", "0/25"),
            ("18/25", "26/25"),
            ("123.40", "0.00"),
            ("Vulkan0", "Vulkan_Host"),
            ("Vulkan0", "CPU_Mapped"),
        ] {
            assert_eq!(offload(&log.replace(src, replacement), "vulkan"), None);
        }
        assert_eq!(
            offload("ggml_vulkan: Found 1 Vulkan devices", "vulkan"),
            None
        );
    }
}
