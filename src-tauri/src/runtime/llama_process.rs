use crate::adapters;
use reqwest::blocking::Client;
use serde_json::Value;
use std::{
    env,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const LLAMA_DEFAULT_HOST: &str = "127.0.0.1";
pub const LLAMA_DEFAULT_PORT: u16 = 18081;
pub const LLAMA_MODEL_ALIAS: &str = "local-model";

#[derive(Debug, Clone)]
pub struct LlamaProcessConfig {
    pub executable: PathBuf,
    pub model_path: PathBuf,
    pub lora_adapter_path: Option<PathBuf>,
    pub vision_projector_path: Option<PathBuf>,
    pub host: String,
    pub port: u16,
    pub context_tokens: u32,
    pub threads: u32,
    pub gpu_layers: i32,
    pub startup_timeout: Duration,
}

fn runtime_has_gpu_backend_v1(executable: &std::path::Path) -> bool {
    executable
        .parent()
        .map(|directory| {
            directory.join("ggml-cuda.dll").is_file()
                || directory.join("ggml-vulkan.dll").is_file()
        })
        .unwrap_or(false)
}
pub fn runtime_acceleration_for_config_v1(
    config: &LlamaProcessConfig,
) -> String {
    if config.gpu_layers == 0 {
        return "cpu".into();
    }

    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return "metal".into();
    }

    if let Some(directory) = config.executable.parent() {
        if let Ok(entries) = std::fs::read_dir(directory) {
            let names = entries
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .map(|name| name.to_ascii_lowercase())
                .collect::<Vec<_>>();

            if names.iter().any(|name| name.contains("ggml-cuda")) {
                return "cuda".into();
            }

            if names.iter().any(|name| name.contains("ggml-vulkan")) {
                return "vulkan".into();
            }
        }
    }

    // Linux must not claim CUDA merely because an NVIDIA device
    // exists: the selected executable must carry the GPU backend.
    #[cfg(target_os = "linux")]
    return "cpu".into();

    #[cfg(not(target_os = "linux"))]
    {
        let detected = adapters::detect_acceleration().backend;

        if matches!(detected.as_str(), "cuda" | "vulkan" | "metal") {
            return detected;
        }

        "cpu".into()
    }
}
impl LlamaProcessConfig {
    pub fn for_model(model_path: impl Into<PathBuf>) -> Result<Self, String> {
        let executable = resolve_llama_server_path_v1()?;

        let gpu_layers = env::var("EDGESWARM_LLAMA_GPU_LAYERS")
            .ok()
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or_else(|| {
                if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                    999
                } else if cfg!(target_os = "windows")
                    && executable
                        .parent()
                        .map(|directory| {
                            directory.join("ggml-cuda.dll").is_file()
                                || directory.join("ggml-vulkan.dll").is_file()
                        })
                        .unwrap_or(false)
                {
                    -1
                } else if cfg!(target_os = "linux")
                    && executable
                        .parent()
                        .map(|directory| {
                            directory.join("libggml-cuda.so").is_file()
                                || directory.join("libggml-vulkan.so").is_file()
                        })
                        .unwrap_or(false)
                {
                    -1
                } else {
                    0
                }
            });

        // A layer request alone cannot establish that a Metal device exists.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let gpu_layers = if adapters::detect_acceleration().backend == "metal" {
            gpu_layers
        } else {
            0
        };

        Ok(Self {
            executable,
            model_path: model_path.into(),
            lora_adapter_path: None,
            vision_projector_path: None,
            host: LLAMA_DEFAULT_HOST.into(),
            port: LLAMA_DEFAULT_PORT,
            context_tokens: 0,
            threads: 8,
            gpu_layers,
            startup_timeout: Duration::from_secs(180),
        })
    }
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }
}

pub struct ManagedLlamaProcess {
    child: Child,
    base_url: String,
    executable: PathBuf,
    acceleration: String,
}

fn ensure_managed_endpoint_available_v1(
    host: &str,
    port: u16,
) -> Result<(), String> {
    let listener =
        TcpListener::bind(
            (host, port)
        )
        .map_err(|_| {
            "llama_server_managed_port_in_use"
                .to_string()
        })?;

    drop(listener);

    Ok(())
}

impl ManagedLlamaProcess {
    pub fn start(config: &LlamaProcessConfig) -> Result<Self, String> {
        Self::start_guarded_v1(config, || Ok(()))
    }

    pub(crate) fn start_guarded_v1(config:&LlamaProcessConfig,
        check:impl FnMut()->Result<(),String>)->Result<Self,String>{
        Self::start_internal_v1(config,None,check,None)
    }

    pub(crate) fn start_context_fitted_v1(config:&LlamaProcessConfig,floor:u32,
        check:impl FnMut()->Result<(),String>)->Result<Self,String>{
        Self::start_internal_v1(config,Some(floor),check,None)
    }

    // The local diagnostic owns both ends of this pipe. Normal node launches
    // never capture model or worker output.
    #[cfg(feature = "dev-tools")]
    pub fn start_smoke_v191(
        config: &LlamaProcessConfig, floor: Option<u32>, log: std::io::PipeWriter,
        check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        if config.host != LLAMA_DEFAULT_HOST || config.port < 20000 {
            return Err("smoke_requires_private_loopback_port".into());
        }
        Self::start_internal_v1(config, floor, check, Some(log))
    }

    #[cfg(feature = "dev-tools")]
    pub fn smoke_slots_v191(&self, config: &LlamaProcessConfig) -> Result<Vec<(u64, u32)>, String> {
        super::context_planner_v1::probe_slot_layout_v1(self.base_url(), &config.model_path)
    }

    fn start_internal_v1(config:&LlamaProcessConfig,fit_floor:Option<u32>,
        mut check:impl FnMut()->Result<(),String>, diagnostic:Option<std::io::PipeWriter>)->Result<Self,String>{
        check()?;

        validate_config(config)?;
        let fit=if let Some(floor)=fit_floor{
            if config.context_tokens!=0||config.lora_adapter_path.is_some()
                ||config.vision_projector_path.is_some()||floor==0{
                return Err("native_fit_launch_profile_invalid".into());
            }
            let ram=crate::core::hardware::HardwareInfo::detect();
            let bytes=std::fs::metadata(&config.model_path).map_err(|e|e.to_string())?.len();
            let (reserve,margin)=super::context_planner_v1::native_fit_memory_margin_v1(
                ram.total_memory_bytes,ram.available_memory_bytes,bytes,
                &runtime_acceleration_for_config_v1(config))?;
            Some((floor,reserve,margin))
        }else{None};


        ensure_managed_endpoint_available_v1(
            &config.host,
            config.port,
        )?;

        let mut command = Command::new(&config.executable);
        command.args(gemma4_thinking_args_v176(&config.model_path));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if gemma_workspace_candidate_192(config, fit_floor) {
            let mut mem = sysinfo::System::new();
            mem.refresh_memory();
            let total = mem.total_memory();
            let available = crate::core::hardware::available_memory_v191(&mem);
            let weights = std::fs::metadata(&config.model_path)
                .map_err(|e| e.to_string())?.len();
            if let Some(size) = gemma_ubatch_192(total, available, weights) {
                command.arg("--ubatch-size").arg(size.to_string());
                println!("MAC_MEMORY_GEMMA_UBATCH={size} TOTAL_MIB={} AVAILABLE_MIB={}",
                    total >> 20, available >> 20);
            } else {
                println!("MAC_MEMORY_GEMMA_UBATCH=default TOTAL_MIB={} AVAILABLE_MIB={}",
                    total >> 20, available >> 20);
            }
        }
        let lfm3_args = lfm3_windows_thinking_args_v177(&config.model_path);
        if !lfm3_args.is_empty() && config.context_tokens != 0 {
            return Err("lfm3_requires_model_native_context".into());
        }
        command.args(lfm3_args);

        // b12102 routes model-loader INFO through the common TRACE level.
        // Set this only on our private child. Debug also includes dry-fit loads.
        #[cfg(feature = "dev-tools")]
        if diagnostic.is_some() {
            command.env("LLAMA_ARG_LOG_VERBOSITY", "4")
                .env("LLAMA_ARG_LOG_COLORS", "off")
                .env_remove("LLAMA_ARG_LOG_JSONL")
                .env_remove("LLAMA_ARG_LOG_FILE");
        }
        let stderr = diagnostic.map(Stdio::from).unwrap_or_else(Stdio::null);

        // Isolate customer prompt state on the patched desktop runtimes.
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        command.args([
            "--cache-ram", "0",
            "--no-cache-idle-slots",
            "--no-cache-prompt",
            "--slot-prompt-similarity", "0",
        ]);


        // SWARM_VISION_PROJECTOR_RUNTIME_V171

        if let Some(projector_path) = config.vision_projector_path.as_ref() {

            if !projector_path.is_file() {

                return Err(

                    "vision_projector_file_missing".into()

                );

            }


            command.arg("--mmproj");

            command.arg(projector_path);

        }


        if let Some(adapter) = config.lora_adapter_path.as_ref() {
            command.arg("--lora").arg(adapter);
        }

        command
            .arg("-m")
            .arg(&config.model_path)
            .arg("--alias")
            .arg(LLAMA_MODEL_ALIAS)
            .arg("--host")
            .arg(&config.host)
            .arg("--port")
            .arg(config.port.to_string())
            .arg("--ctx-size")
            .arg(config.context_tokens.to_string())
            .arg("--threads")
            .arg(config.threads.to_string())
            .arg("--n-gpu-layers")
            .arg(config.gpu_layers.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        if let Some((floor,_,margin))=fit{
            command.args(["--fit","on","--fit-ctx"])
                .arg(floor.to_string()).arg("--fit-target")
                .arg(margin.to_string());
            println!("NATIVE_CONTEXT_FIT_REQUESTED floor={floor} margin_mib={margin}");
        }
        check()?;
        let child = command
            .spawn()
            .map_err(|e| format!("llama_server_spawn_failed:{e}"))?;

        let mut managed = Self {
            child,
            base_url: config.base_url(),
            executable: config.executable.clone(),
            acceleration: runtime_acceleration_for_config_v1(config),
        };

        if let Err(error) = managed.wait_until_ready(config.startup_timeout,&mut check) {
            managed.stop();
            return Err(error);
        }

        if let Some((_,reserve,_))=fit{
            check()?;
            if crate::core::hardware::HardwareInfo::detect().available_memory_bytes<reserve{
                managed.stop_verified_v1()?;
                return Err("native_fit_post_start_memory_pressure".into());
            }
        }
        Ok(managed)
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }
    pub fn executable_path(&self) -> &std::path::Path {
        &self.executable
    }

    pub fn acceleration(&self) -> &str {
        &self.acceleration
    }

    // MANAGED_LLAMA_EXIT_OBSERVATION_V1
    pub fn observed_exit_v1(&mut self) -> Result<Option<std::process::ExitStatus>, String> {
        self.child.try_wait()
            .map_err(|e| format!("managed_llama_exit_observation_failed:{e}"))
    }

    pub fn stop_verified_v1(&mut self) -> Result<(), String> {
        if self.observed_exit_v1()?.is_none() {
            if self.child.kill().is_err() && self.observed_exit_v1()?.is_none() {
                return Err("managed_runtime_stop_failed".into());
            }
            self.child.wait().map_err(|_| "managed_runtime_wait_failed")?;
        }
        if self.observed_exit_v1()?.is_none() {
            return Err("managed_runtime_exit_not_confirmed".into());
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        match self.child.try_wait() {
            Ok(Some(_)) => {}
            _ => {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    fn wait_until_ready(&mut self, timeout: Duration, check:&mut impl FnMut()->Result<(),String>) -> Result<(), String> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(3))
            .no_proxy()
            .build()
            .map_err(|e| format!("llama_health_client_failed:{e}"))?;

        let deadline = Instant::now() + timeout;
        let health_url = format!("{}/health", self.base_url);

        while Instant::now() < deadline {
            check()?;
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(format!("llama_server_exited_before_ready:{status}"));
            }

            if let Ok(response) = client.get(&health_url).send() {
                if response.status().is_success() {
                    let healthy = response
                        .json::<Value>()
                        .ok()
                        .and_then(|value| {
                            value
                                .get("status")
                                .and_then(Value::as_str)
                                .map(|status| status.eq_ignore_ascii_case("ok"))
                        })
                        .unwrap_or(true);

                    if healthy {
                        check()?;
                        return Ok(());
                    }
                }
            }

            thread::sleep(Duration::from_millis(500));
        }

        Err("llama_server_startup_timeout".into())
    }
}

impl Drop for ManagedLlamaProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn resolve_cpu_llama_server_path_v1() -> Result<PathBuf, String> {
    let filename = runtime_executable_filename_v1();

    if let Ok(executable) = env::current_exe() {
        if let Some(dir) = executable.parent() {
            for path in [
                dir.join("resources").join("runtime").join("current").join(filename),
                dir.join("runtime").join("current").join(filename),
                dir.join("runtime").join(filename),
            ] {
                if path.is_file() {
                    return Ok(path);
                }
            }
        }
    }

    Err("cpu_llama_server_not_installed".into())
}

pub fn start_managed_llama_with_cpu_fallback_v1(
    config: &LlamaProcessConfig,
) -> Result<ManagedLlamaProcess, String> {
    let requested = runtime_acceleration_for_config_v1(config);

    match ManagedLlamaProcess::start(config) {
        Ok(runtime) => Ok(runtime),
        Err(primary_error) if requested == "cuda" || requested == "vulkan" => {
            println!("LLAMA_ACCELERATED_RUNTIME_FAILED={primary_error}");
            println!("LLAMA_CPU_FALLBACK_ATTEMPTED=true");

            let mut fallback = config.clone();
            fallback.executable = resolve_cpu_llama_server_path_v1()?;
            fallback.gpu_layers = 0;

            let runtime = ManagedLlamaProcess::start(&fallback)?;
            println!("LLAMA_CPU_FALLBACK_ACTIVE=true");
            Ok(runtime)
        }
        Err(error) => Err(error),
    }
}
pub fn resolve_model_root_v1() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("EDGESWARM_MODEL_ROOT") {
        let path = PathBuf::from(path);

        if path.is_dir() {
            return Ok(path);
        }

        return Err("configured_model_root_not_directory".into());
    }

    let app_data = adapters::app_data_dir();
    let mut candidates = Vec::new();

    if let Some(parent) = app_data.parent() {
        candidates.push(parent.join("models"));
    }

    candidates.push(app_data.join("models"));

    candidates
        .into_iter()
        .find(|path| path.is_dir())
        .ok_or_else(|| "model_root_not_installed".into())
}

fn find_runtime_executable_v1(
    root: &std::path::Path,
    filename: &str,
    depth: u8,
) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }

    let mut entries = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect::<Vec<_>>();

    entries.sort();

    for path in &entries {
        if path.is_file()
            && path.file_name().and_then(|value| value.to_str()) == Some(filename)
        {
            return Some(path.clone());
        }
    }

    for path in entries {
        if path.is_dir() {
            if let Some(found) =
                find_runtime_executable_v1(&path, filename, depth - 1)
            {
                return Some(found);
            }
        }
    }

    None
}

pub fn resolve_llama_server_path_v1() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("EDGESWARM_LLAMA_SERVER_PATH") {
        let path = PathBuf::from(path);

        if path.is_file() {
            return Ok(path);
        }

        return Err("configured_llama_server_not_file".into());
    }

    let filename = runtime_executable_filename_v1();

    // WINDOWS_ACCELERATED_RUNTIME_SELECTION_V1
    #[cfg(target_os = "windows")]
    {
        let acceleration = adapters::detect_acceleration();

        let variant = match acceleration.backend.as_str() {
            "cuda" => Some("cuda"),
            "vulkan" => Some("vulkan"),
            _ => None,
        };

        if let Some(variant) = variant {
            if let Ok(executable) = env::current_exe() {
                if let Some(directory) = executable.parent() {
                    let path = directory
                        .join("resources")
                        .join("runtime")
                        .join(variant)
                        .join("current")
                        .join(filename);

                    if path.is_file() {
                        println!("LLAMA_RUNTIME_VARIANT={variant}");
                        return Ok(path);
                    }
                }
            }

            println!(
                "LLAMA_ACCELERATED_RUNTIME_UNAVAILABLE={}",
                acceleration.backend
            );
        }
    }
    // LINUX_V174_ARCH_AWARE_GPU_RUNTIME_SELECTION
    // An NVIDIA device may use a verified bundled CUDA runtime.
    // Vulkan is an explicit opt-in after host GPU qualification.
    // Missing backends always fall back to the packaged CPU runtime.
    #[cfg(target_os = "linux")]
    {
        let variant_override = env::var("EDGESWARM_LLAMA_RUNTIME_VARIANT")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let device_backend = adapters::detect_acceleration().backend;

        // LINUX_AUTO_RUNTIME_COMPAT_V1
        let variants: &[&str] = match variant_override.as_str() {
            "cpu" => &[],
            "cuda" if device_backend == "cuda" => &["cuda", "vulkan"],
            "vulkan" => &["vulkan"],
            "" if device_backend == "cuda" => &["cuda", "vulkan"],
            "" => &["vulkan"],
            _ => {
                println!("LLAMA_RUNTIME_VARIANT_UNSUPPORTED_OR_UNAVAILABLE={variant_override}");
                &[]
            }
        };

        for &variant in variants {
            if let Ok(executable) = env::current_exe() {
                if let Some(directory) = executable.parent() {
                    let backend_lib = if variant == "cuda" {
                        "libggml-cuda.so"
                    } else {
                        "libggml-vulkan.so"
                    };
                    let path = directory.join("runtime")
                        .join(variant)
                        .join("current")
                        .join(filename);
                    if path.is_file()
                        && path.parent()
                            .map(|parent| parent.join(backend_lib).is_file())
                            .unwrap_or(false)
                    {
                        // Runtime shared-library availability must be checked
                        // on the actual deployment host. A CUDA package on a
                        // non-CUDA server must not claim GPU acceleration.
                        let usable = Command::new(&path)
                            .arg("--list-devices")
                            .output()
                            .map(|out| {
                                let listing = format!(
                                    "{}\n{}",
                                    String::from_utf8_lossy(&out.stdout),
                                    String::from_utf8_lossy(&out.stderr)
                                ).to_ascii_lowercase();
                                out.status.success() && listing.lines().any(|line| {
                                    let label = line.trim().split(":").next().unwrap_or("");
                                    label.strip_prefix(variant)
                                        .map(|index| !index.is_empty()
                                            && index.bytes().all(|b| b.is_ascii_digit()))
                                        .unwrap_or(false)
                                })
                            })
                            .unwrap_or(false);
                        if usable {
                            println!("LLAMA_RUNTIME_VARIANT={variant}");
                            return Ok(path);
                        }
                        println!("LLAMA_RUNTIME_VARIANT_UNUSABLE={variant}");
                    } else {
                        println!("LLAMA_RUNTIME_VARIANT_MISSING={variant}");
                    }
                }
            }
        }
    }

    // UNIFIED_BUNDLED_LLAMA_RUNTIME_V1
    // Each supported release ships its native llama runtime under
    // runtime/current beside the EdgeSwarm executable.
    if let Ok(executable) = env::current_exe() {
        if let Some(executable_dir) = executable.parent() {
            let packaged = [
                executable_dir
                    .join("runtime")
                    .join("current")
                    .join(filename),
                executable_dir
                    .join("runtime")
                    .join(filename),
                executable_dir
                    .join("resources")
                    .join("runtime")
                    .join("current")
                    .join(filename),
            ];

            if let Some(path) =
                packaged.into_iter().find(|path| path.is_file())
            {
                return Ok(path);
            }
        }
    }

    // Preserve the existing locally provisioned runtime fallback.
    let runtime_root = adapters::app_data_dir().join("runtime");

    let candidates = [
        runtime_root.join("current").join(filename),
        runtime_root.join(filename),
    ];

    if let Some(path) = candidates.into_iter().find(|path| path.is_file()) {
        return Ok(path);
    }

    find_runtime_executable_v1(&runtime_root, filename, 4)
        .ok_or_else(|| "llama_server_not_installed".into())
}

fn runtime_executable_filename_v1() -> &'static str {
    if cfg!(target_os = "windows") {
        "llama-server.exe"
    } else {
        "llama-server"
    }
}

fn validate_config(config: &LlamaProcessConfig) -> Result<(), String> {
    if !config.executable.is_file() {
        return Err("llama_server_not_file".into());
    }

    if !config.model_path.is_file() {
        return Err("llama_model_not_file".into());
    }

    if let Some(adapter) = config.lora_adapter_path.as_ref() {
        if !adapter.is_file() {
            return Err("llama_lora_adapter_not_file".into());
        }
    }

    if config.host != "127.0.0.1" && config.host != "localhost" {
        return Err("llama_server_non_localhost_rejected".into());
    }

    if config.port == 0 {
        return Err("llama_server_invalid_port".into());
    }

    if config.threads == 0 {
        return Err("llama_server_invalid_runtime_config".into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn managed_exit_detection_test_v1() {
        let child = Command::new("cmd.exe")
            .args(["/D", "/C", "exit /B 37"])
            .spawn().expect("spawn test process");
        let mut runtime = ManagedLlamaProcess {
            child,
            base_url: String::new(),
            executable: PathBuf::new(),
            acceleration: "cpu".into(),
        };
        let start = Instant::now();
        let observed = loop {
            if let Some(status) = runtime.observed_exit_v1().unwrap() {
                break status;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(observed.code(), Some(37));
    }

    #[test]
    fn base_url_is_local() {
        let config = LlamaProcessConfig {
            executable: PathBuf::from("server"),
            model_path: PathBuf::from("model.gguf"),
            lora_adapter_path: None,
            vision_projector_path: None,
            host: "127.0.0.1".into(),
            port: 18081,
            context_tokens: 4096,
            threads: 8,
            gpu_layers: 0,
            startup_timeout: Duration::from_secs(1),
        };

        assert_eq!(config.base_url(), "http://127.0.0.1:18081");
    }

    #[test]
    fn model_alias_matches_http_executor_contract() {
        assert_eq!(LLAMA_MODEL_ALIAS, "local-model");
    }

    #[test]
    fn executable_name_matches_platform() {
        if cfg!(target_os = "windows") {
            assert_eq!(runtime_executable_filename_v1(), "llama-server.exe");
        } else {
            assert_eq!(runtime_executable_filename_v1(), "llama-server");
        }
    }

    #[test]
    fn managed_runtime_rejects_occupied_port_v1() {
        let listener =
            TcpListener::bind(
                ("127.0.0.1", 0)
            )
            .unwrap();

        let port =
            listener
                .local_addr()
                .unwrap()
                .port();

        assert_eq!(
            ensure_managed_endpoint_available_v1(
                "127.0.0.1",
                port,
            )
            .unwrap_err(),
            "llama_server_managed_port_in_use"
        );
    }
}

fn gemma4_thinking_args_v176(path: &std::path::Path) -> &'static [&'static str] {
    if cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && path.file_name().and_then(|v| v.to_str()) == Some("gemma-4-E4B_q4_0-it.gguf")
    {
        &["--jinja", "--reasoning", "on", "--reasoning-budget", "-1",
          "--reasoning-format", "deepseek"]
    } else {
        &[]
    }
}

fn lfm3_windows_thinking_args_v177(path: &std::path::Path) -> &'static [&'static str] {
    if cfg!(target_os = "windows")
        && path.file_name().and_then(|v| v.to_str()) == Some("LFM3-1.7B-Q4_K_M.gguf")
    {
        &["--jinja", "--reasoning", "on", "--reasoning-budget", "-1",
          "--reasoning-format", "deepseek", "--parallel", "1",
          "--no-context-shift", "--n-predict", "-1"]
    } else {
        &[]
    }
}

#[cfg(all(test, target_os = "windows"))]
mod lfm3_thinking_v177 {
    use super::*;
    use std::path::Path;

    #[test]
    fn lfm3_keeps_full_native_context_and_unrestricted_thinking() {
        assert_eq!(lfm3_windows_thinking_args_v177(Path::new("LFM3-1.7B-Q4_K_M.gguf")),
            &["--jinja", "--reasoning", "on", "--reasoning-budget", "-1",
              "--reasoning-format", "deepseek", "--parallel", "1",
              "--no-context-shift", "--n-predict", "-1"]);
        assert!(lfm3_windows_thinking_args_v177(Path::new("Qwen2.5-7B-Instruct-Q4_K_M.gguf")).is_empty());
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod gemma4_thinking_v176 {
    use super::*;
    use std::path::Path;

    #[test]
    fn gemma_thinking_is_unrestricted() {
        assert_eq!(gemma4_thinking_args_v176(Path::new("gemma-4-E4B_q4_0-it.gguf")),
            &["--jinja", "--reasoning", "on", "--reasoning-budget", "-1",
              "--reasoning-format", "deepseek"]);
    }

    #[test]
    fn existing_models_are_unchanged() {
        assert!(gemma4_thinking_args_v176(Path::new("Qwen2.5-7B-Instruct-Q4_K_M.gguf")).is_empty());
        assert!(gemma4_thinking_args_v176(Path::new("LFM3-1.7B-Q4_K_M.gguf")).is_empty());
    }
}


// Only tune temporary graph workspace for unfitted Gemma E4B text inference.
// Leave logical batch, context, KV data types, reasoning and parallelism alone.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn gemma_workspace_candidate_192(c: &LlamaProcessConfig, fit_floor: Option<u32>) -> bool {
    fit_floor.is_none() && c.context_tokens == 0 && c.gpu_layers != 0
        && c.vision_projector_path.is_none() && c.lora_adapter_path.is_none()
        && c.model_path.file_name().and_then(|s| s.to_str()) == Some("gemma-4-E4B_q4_0-it.gguf")
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn gemma_ubatch_192(total: u64, free: u64, weights: u64) -> Option<u32> {
    const GIB: u64 = 1 << 30;
    if total == 0 || free == 0 || free > total || weights == 0 || weights > total {
        return None;
    }
    let remaining = free.saturating_sub(weights)
        .saturating_sub(crate::core::mac_memory192::reserve(total));
    if total <= 16 * GIB || remaining <= 3 * GIB { Some(64) } else { None }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod gemma_workspace_tests_192 {
    use super::*;
    #[test]
    fn constrained_and_roomy_mac_profiles() {
        let mib = 1_u64 << 20;
        assert_eq!(gemma_ubatch_192(16384*mib, 9092*mib, 4917*mib), Some(64));
        assert_eq!(gemma_ubatch_192(24576*mib, 10100*mib, 4917*mib), Some(64));
        assert_eq!(gemma_ubatch_192(32768*mib, 22000*mib, 4917*mib), None);
        assert_eq!(gemma_ubatch_192(0, 0, 4917*mib), None);
        assert_eq!(gemma_ubatch_192(8192*mib, 9092*mib, 4917*mib), None);
    }
    #[test]
    fn only_plain_unfitted_gemma_on_metal() {
        let mut c = LlamaProcessConfig {
            executable: "llama-server".into(), model_path: "gemma-4-E4B_q4_0-it.gguf".into(),
            lora_adapter_path: None, vision_projector_path: None,
            host: "127.0.0.1".into(), port: 25000, context_tokens: 0, threads: 8,
            gpu_layers: 999, startup_timeout: std::time::Duration::from_secs(60),
        };
        assert!(gemma_workspace_candidate_192(&c, None));
        assert!(!gemma_workspace_candidate_192(&c, Some(8192)));
        c.gpu_layers = 0;
        assert!(!gemma_workspace_candidate_192(&c, None));
        c.gpu_layers = 999;
        c.context_tokens = 4096;
        assert!(!gemma_workspace_candidate_192(&c, None));
        c.context_tokens = 0;
        c.lora_adapter_path = Some("adapter".into());
        assert!(!gemma_workspace_candidate_192(&c, None));
        c.lora_adapter_path = None;
        c.vision_projector_path = Some("vision".into());
        assert!(!gemma_workspace_candidate_192(&c, None));
        c.vision_projector_path = None;
        c.model_path = "Qwen2.5-7B-Instruct-Q4_K_M.gguf".into();
        assert!(!gemma_workspace_candidate_192(&c, None));
    }
}
