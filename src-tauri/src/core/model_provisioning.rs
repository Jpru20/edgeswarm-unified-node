use crate::{adapters, core::certificate_match::sha256_file};
use reqwest::{
    blocking::Client,
    header::{CONTENT_RANGE, RANGE},
    StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::{
    env,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadProgressV1 {
    pub status: String,
    pub filename: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: f64,
    pub bytes_per_second: f64,
    pub eta_seconds: Option<u64>,
}

static MODEL_DOWNLOAD_PROGRESS: OnceLock<Mutex<Option<ModelDownloadProgressV1>>> = OnceLock::new();
static MODEL_DOWNLOAD_LAST_PERCENT: AtomicU64 = AtomicU64::new(u64::MAX);

fn progress_store_v1() -> &'static Mutex<Option<ModelDownloadProgressV1>> {
    MODEL_DOWNLOAD_PROGRESS.get_or_init(|| Mutex::new(None))
}

pub fn model_download_progress_v1() -> Option<ModelDownloadProgressV1> {
    progress_store_v1().lock().ok().and_then(|v| v.clone())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelArtifactV1 {
    pub model_id: Option<String>,
    pub filename: String,
    pub download_url: String,
    pub sha256: String,
    pub artifact_role: String,
}

#[derive(Debug, Clone)]
pub struct ModelRecommendationV1 {
    pub model_id: String,
    pub capability: Option<String>,
    pub runtime: String,
    pub level: u64,
    pub should_download: bool,
    pub download_blocked: bool,
    pub files: Vec<ModelArtifactV1>,
}

pub fn model_root_v1() -> PathBuf {
    env::var_os("EDGESWARM_MODEL_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let app_data = adapters::app_data_dir();

            #[cfg(target_os = "macos")]
            if let Some(parent) = app_data.parent() {
                return parent.join("models");
            }

            app_data.join("models")
        })
}

fn artifact_from_value(value: &Value) -> Result<ModelArtifactV1, String> {
    let filename = value
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    if filename.is_empty() || filename.contains('/') || filename.contains('\\') {
        return Err("invalid_model_filename".into());
    }

    let download_url = value
        .get("downloadUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    if !download_url.starts_with("https://") {
        return Err("invalid_model_download_url".into());
    }

    let sha256 = value
        .get("sha256")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("model_sha256_required".into());
    }

    let model_id = value
        .get("modelId")
        .or_else(|| value.get("model_id"))
        .or_else(|| value.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let artifact_role = value
        .get("artifactRole")
        .or_else(|| value.get("artifact_role"))
        .and_then(Value::as_str)
        .unwrap_or("model")
        .trim()
        .to_ascii_lowercase();

    if artifact_role != "model"
        && artifact_role != "vision_projector"
    {
        return Err(format!(
            "unsupported_model_artifact_role:{artifact_role}"
        ));
    }

    Ok(ModelArtifactV1 {
        model_id,
        filename,
        download_url,
        sha256,
        artifact_role,
    })
}

pub fn parse_model_recommendation_v1(value: &Value) -> Result<ModelRecommendationV1, String> {
    let model = value
        .get("recommendedModel")
        .ok_or_else(|| "recommended_model_missing".to_string())?;

    let model_id = model
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    if model_id.is_empty() {
        return Err("recommended_model_id_missing".into());
    }

    let runtime=model.get("runtime").and_then(Value::as_str)
        .unwrap_or("llama.cpp");
    let engine_profile=matches!(runtime,"zinc"|"gizinfer");
    if engine_profile&&(model.get("filename").is_some()
        ||model.get("downloadUrl").is_some()
        ||model.get("files").is_some_and(|v|
            !v.as_array().is_some_and(|a|a.is_empty()))){
        return Err("engine_artifacts_must_use_signed_registry".into());
    }

    let mut files = Vec::new();

    if let Some(pack) = model.get("files").and_then(Value::as_array) {
        for file in pack {
            files.push(artifact_from_value(file)?);
        }
    }

    if files.is_empty() && model.get("filename").is_some() && model.get("downloadUrl").is_some() {
        files.push(artifact_from_value(model)?);
    }

    let should_download = value
        .get("shouldDownload")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let deterministic_only = model
        .get("capability")
        .and_then(Value::as_str)
        .map(|v| {
            v.eq_ignore_ascii_case(
                "Deterministic-Only",
            )
        })
        .unwrap_or(false);

    let download_blocked = model
        .get("downloadBlocked")
        .or_else(|| {
            model.get("download_blocked")
        })
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if files.is_empty()
        && !(deterministic_only && !should_download)
        && !download_blocked
        && !engine_profile
    {
        return Err(
            "recommended_model_files_missing".into()
        );
    }

    Ok(ModelRecommendationV1 {
        model_id,
        capability: model
            .get("capability")
            .and_then(Value::as_str)
            .map(str::to_string),
        runtime: model
            .get("runtime")
            .and_then(Value::as_str)
            .unwrap_or("llama.cpp")
            .to_string(),
        level:
            model
                .get("level")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        should_download,
        download_blocked,
        files,
    })
}

pub fn fetch_model_recommendation_v1(
    base_url: &str,
    hardware_payload: &Value,
) -> Result<ModelRecommendationV1, String> {
    let url = format!(
        "{}/node/model-recommendation",
        base_url.trim_end_matches('/')
    );

    let response = Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("model_http_client_failed:{e}"))?
        .post(url)
        .json(hardware_payload)
        .send()
        .map_err(|e| format!("model_recommendation_request_failed:{e}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "model_recommendation_http_{}",
            response.status().as_u16()
        ));
    }

    let value = response
        .json::<Value>()
        .map_err(|e| format!("model_recommendation_json_failed:{e}"))?;

    parse_model_recommendation_v1(&value)
}

pub fn verify_model_artifact_v1(root: &Path, artifact: &ModelArtifactV1) -> bool {
    let path = root.join(&artifact.filename);

    if !path.is_file() {
        return false;
    }

    sha256_file(&path)
        .map(|actual| actual.eq_ignore_ascii_case(&artifact.sha256))
        .unwrap_or(false)
}

fn update_download_progress_v1(
    filename: &str,
    downloaded: u64,
    total: u64,
    started: Instant,
    session_start: u64,
    status: &str,
) {
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    let speed = downloaded.saturating_sub(session_start) as f64 / elapsed;
    let percent = if total == 0 {
        0.0
    } else {
        downloaded as f64 * 100.0 / total as f64
    };
    let eta = if speed > 1.0 {
        Some((total.saturating_sub(downloaded) as f64 / speed).ceil() as u64)
    } else {
        None
    };

    if let Ok(mut slot) = progress_store_v1().lock() {
        *slot = Some(ModelDownloadProgressV1 {
            status: status.into(),
            filename: filename.into(),
            downloaded_bytes: downloaded,
            total_bytes: total,
            percent,
            bytes_per_second: speed,
            eta_seconds: eta,
        });
    }

    let whole = percent.floor().clamp(0.0, 100.0) as u64;
    if MODEL_DOWNLOAD_LAST_PERCENT.swap(whole, AtomicOrdering::Relaxed) != whole {
        println!(
            "MODEL_DOWNLOAD_PROGRESS={filename}|{downloaded}|{total}|{percent:.1}|{speed:.0}|{}",
            eta.unwrap_or(0)
        );
    }
}

fn remote_artifact_size_v1(client: &Client, artifact: &ModelArtifactV1) -> Result<u64, String> {
    let response = client
        .get(&artifact.download_url)
        .header(RANGE, "bytes=0-0")
        .send()
        .map_err(|e| format!("model_download_size_probe_failed:{e}"))?;

    if response.status() != StatusCode::PARTIAL_CONTENT {
        return Err(format!(
            "model_download_size_probe_http_{}",
            response.status().as_u16()
        ));
    }

    let raw = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| "model_download_size_content_range_missing".to_string())?;

    let total = raw
        .strip_prefix("bytes 0-0/")
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| format!("model_download_size_content_range_invalid:{raw}"))?;

    if total == 0 {
        return Err("model_download_size_zero".into());
    }

    Ok(total)
}

pub fn set_model_download_stage_v1(status: &str) {
    if let Ok(mut slot) = progress_store_v1().lock() {
        if let Some(progress) = slot.as_mut() {
            progress.status = status.to_string();
        }
    }
}

fn blocked_large_model_v1(
    recommendation: &ModelRecommendationV1,
) -> bool {
    recommendation.download_blocked
}

fn validate_content_range_v1(
    response: &reqwest::blocking::Response,
    start: u64,
    end: u64,
    total: u64,
) -> Result<(), String> {
    let actual = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "model_range_content_range_missing".to_string())?;
    let expected = format!("bytes {start}-{end}/{total}");
    if actual.trim() != expected {
        return Err(format!(
            "model_range_content_range_mismatch:expected={expected}:actual={actual}"
        ));
    }
    let expected_len = end - start + 1;
    if response.content_length() != Some(expected_len) {
        return Err("model_range_content_length_mismatch".into());
    }
    Ok(())
}

#[derive(Clone,Default)]
struct DownloadGuardV1(Option<Arc<AtomicBool>>);

impl DownloadGuardV1 {
    fn controlled(&self)->bool { self.0.is_some() }

    fn check(&self)->Result<(),String>{
        if self.0.as_ref().is_some_and(|v|v.load(AtomicOrdering::Acquire)){
            return Err("model_provisioning_cancelled".into());
        }
        Ok(())
    }

    fn hash(&self,path:&Path)->Result<String,String>{
        crate::core::certificate_match::sha256_file_guarded_v1(
            path, || self.check())
    }
}

fn copy_guarded_v1(root:&Path,input:&mut File,out:&mut File,guard:&DownloadGuardV1)
    ->Result<(),String>{
    let mut buffer=vec![0u8;1024*1024];
    loop{
        guard.check()?;
        let n=input.read(&mut buffer).map_err(|e|e.to_string())?;
        guard.check()?;
        if n==0{return Ok(());}
        storage192::check_write(root,n as u64)?;
        out.write_all(&buffer[..n]).map_err(|e|e.to_string())?;
    }
}

fn download_range_part_v1(
    client: Client,
    artifact: ModelArtifactV1,
    path: PathBuf,
    start: u64,
    end: u64,
    progress: Arc<AtomicU64>,
    total: u64,
    session_start: u64,
    started: Instant,
    guard: DownloadGuardV1,
) -> Result<(), String> {
    let expected = end - start + 1;
    let mut attempt=0u64;
    loop {
        guard.check()?;
        let existing = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if existing == expected {
            return Ok(());
        }
        if existing > expected {
            fs::remove_file(&path).map_err(|e|e.to_string())?;
            continue;
        }
        let from = start + existing;
        let to=if guard.controlled(){
            end.min(from.saturating_add(8*1024*1024-1))
        }else{end};
        let target=to-start+1;
        let result = (|| -> Result<(), String> {
            let mut response = client
                .get(&artifact.download_url)
                .header(RANGE, format!("bytes={from}-{to}"))
                .send()
                .map_err(|e| format!("model_range_request_failed:{e}"))?;
            if response.status() != StatusCode::PARTIAL_CONTENT {
                return Err(format!("model_range_http_{}", response.status().as_u16()));
            }
            validate_content_range_v1(&response, from, to, total)?;
            let mut out = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|e| format!("model_range_open_failed:{e}"))?;
            let mut written = existing;
            let mut buffer = vec![0u8; 1024 * 1024];
            while written < target {
                guard.check()?;
                let n = response
                    .read(&mut buffer)
                    .map_err(|e| format!("model_range_read_failed:{e}"))?;
                if n == 0 {
                    break;
                }
                let take = n.min((target - written) as usize);
                guard.check()?;
                if written%(16<<20)<take as u64||written==existing{
                    storage192::check_write(path.parent().ok_or("storage192_part")?,64<<20)?;
                }
                out.write_all(&buffer[..take])
                    .map_err(|e| format!("model_range_write_failed:{e}"))?;
                written += take as u64;
                let done = progress.fetch_add(take as u64, AtomicOrdering::Relaxed) + take as u64;
                update_download_progress_v1(
                    &artifact.filename,
                    done,
                    total,
                    started,
                    session_start,
                    "downloading",
                );
            }
            out.flush()
                .map_err(|e| format!("model_range_flush_failed:{e}"))?;
            if written != target {
                return Err("model_range_incomplete".into());
            }
            Ok(())
        })();
        guard.check()?;
        if result.is_ok(){
            attempt=0;
            continue;
        }
        attempt+=1;
        if attempt>=5{return Err("model_range_retries_exhausted".into());}
        for _ in 0..(attempt*20).min(100){
            guard.check()?;
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn assemble_verified_model_v1(
    root: &Path,
    artifact: &ModelArtifactV1,
    prefix: &Path,
    parts: &[PathBuf],
    total: u64,
    started: Instant,
    session_start: u64,
    guard: &DownloadGuardV1,
) -> Result<PathBuf, String> {
    guard.check()?;
    let final_path = root.join(&artifact.filename);
    let assembly = root.join(format!("{}.download.assembled", artifact.filename));
    let _ = fs::remove_file(&assembly);
    let mut out =
        File::create(&assembly).map_err(|e| format!("model_assembly_create_failed:{e}"))?;
    if prefix.is_file() {
        let mut input = File::open(prefix).map_err(|e| format!("model_prefix_open_failed:{e}"))?;
        copy_guarded_v1(root,&mut input, &mut out, guard).map_err(|e| format!("model_prefix_copy_failed:{e}"))?;
    }
    for part in parts {
        let mut input = File::open(part).map_err(|e| format!("model_part_open_failed:{e}"))?;
        copy_guarded_v1(root,&mut input, &mut out, guard).map_err(|e| format!("model_part_copy_failed:{e}"))?;
    }
    out.flush()
        .map_err(|e| format!("model_assembly_flush_failed:{e}"))?;
    if fs::metadata(&assembly).map(|m| m.len()).unwrap_or(0) != total {
        return Err("model_assembly_size_mismatch".into());
    }
    update_download_progress_v1(
        &artifact.filename,
        total,
        total,
        started,
        session_start,
        "verifying",
    );
    if guard.controlled(){
        out.sync_all().map_err(|e|e.to_string())?;
    }
    drop(out);
    let actual = guard.hash(&assembly)?;
    if !actual.eq_ignore_ascii_case(&artifact.sha256) {
        set_model_download_stage_v1("error");
        let _ = fs::remove_file(&assembly);
        let _ = fs::remove_file(prefix);
        for part in parts {
            let _ = fs::remove_file(part);
        }
        let manifest = root.join(format!("{}.download.sha256", artifact.filename));
        let _ = fs::remove_file(manifest);
        return Err(format!(
            "model_sha256_mismatch:expected={}:actual={}",
            artifact.sha256, actual
        ));
    }
    guard.check()?;
    if guard.controlled(){
        fs::hard_link(&assembly,&final_path)
            .map_err(|_|"model_no_replace_install_failed")?;
        fs::remove_file(&assembly).map_err(|e|e.to_string())?;
    }else{
        fs::rename(&assembly,&final_path)
            .map_err(|e|format!("model_atomic_install_failed:{e}"))?;
    }
    let _ = fs::remove_file(prefix);
    for part in parts {
        let _ = fs::remove_file(part);
    }
    update_download_progress_v1(
        &artifact.filename,
        total,
        total,
        started,
        session_start,
        "installed",
    );
    Ok(final_path)
}

fn download_sized_artifact_v190(
    client:&Client,root:&Path,artifact:&ModelArtifactV1,
    guard:&DownloadGuardV1,expected_bytes:Option<u64>,
)->Result<PathBuf,String>{
    guard.check()?;
    fs::create_dir_all(root).map_err(|e| format!("model_directory_failed:{e}"))?;
    if guard.controlled(){
        if let Some(hash)=idle_file_hash_v1(&root.join(&artifact.filename),guard)?{
            if hash.eq_ignore_ascii_case(&artifact.sha256){
                return Ok(root.join(&artifact.filename));
            }
            return Err("staged_artifact_identity_conflict".into());
        }
    }else if verify_model_artifact_v1(root, artifact) {
        return Ok(root.join(&artifact.filename));
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let newly_managed = matches!(
        fs::symlink_metadata(root.join(&artifact.filename)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    );

    if root.join(&artifact.filename).try_exists().map_err(|e|e.to_string())?{
        return Err("storage192_artifact_conflict".into())
    }
    let prefix = root.join(format!("{}.download", artifact.filename));
    let manifest = root.join(format!("{}.download.sha256", artifact.filename));
    let assembly = root.join(format!("{}.download.assembled", artifact.filename));

    let checkpoint_valid = fs::read_to_string(&manifest)
        .ok()
        .map(|v| v.trim().eq_ignore_ascii_case(&artifact.sha256))
        == Some(true);
    let legacy_checkpoint = !manifest.exists() && prefix.is_file();

    if legacy_checkpoint {
        fs::write(&manifest, &artifact.sha256)
            .map_err(|e| format!("model_checkpoint_manifest_failed:{e}"))?;
    } else if !checkpoint_valid {
        let _ = fs::remove_file(&prefix);
        let _ = fs::remove_file(&assembly);
        for i in 0..8 {
            let _ = fs::remove_file(root.join(format!("{}.download.part-{i}", artifact.filename)));
        }
        fs::write(&manifest, &artifact.sha256)
            .map_err(|e| format!("model_checkpoint_manifest_failed:{e}"))?;
    }

    let total = remote_artifact_size_v1(client, artifact)?;
    if expected_bytes.is_some_and(|expected|expected!=total){
        return Err("signed_artifact_remote_size_mismatch".into());
    }
    storage192::check_write(root,total.checked_mul(2).ok_or("storage192_overflow")?)?;
    let required = total.checked_mul(2)
        .and_then(|n| n.checked_add(1024*1024*1024))
        .ok_or("model_download_disk_budget_overflow")?;
    let available = fs2::available_space(root)
        .map_err(|_| "model_download_disk_capacity_unavailable")?;
    if available < required {
        return Err("model_download_insufficient_staging_space".into());
    }

    if total == 0 {
        return Err("model_download_size_zero".into());
    }
    let mut prefix_len = fs::metadata(&prefix).map(|m| m.len()).unwrap_or(0);
    if prefix_len > total {
        let _ = fs::remove_file(&prefix);
        prefix_len = 0;
    }

    let remaining = total.saturating_sub(prefix_len);
    let workers = if remaining == 0 {
        0
    } else {
        4u64.min(remaining)
    };
    let chunk = if workers == 0 {
        0
    } else {
        (remaining + workers - 1) / workers
    };
    let mut parts = Vec::new();

    for i in 0..workers {
        let start = prefix_len + i * chunk;
        if start >= total {
            break;
        }
        let end = (start + chunk - 1).min(total - 1);
        let path = root.join(format!("{}.download.part-{i}", artifact.filename));
        let expected = end - start + 1;
        if fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > expected {
            let _ = fs::remove_file(&path);
        }
        parts.push((path, start, end));
    }

    let session_start = prefix_len
        + parts
            .iter()
            .map(|(p, _, _)| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
            .sum::<u64>();
    let progress = Arc::new(AtomicU64::new(session_start));
    let started = Instant::now();
    update_download_progress_v1(
        &artifact.filename,
        session_start,
        total,
        started,
        session_start,
        "downloading",
    );

    let mut handles = Vec::new();
    for (path, start, end) in parts.iter().cloned() {
        let c = client.clone();
        let a = artifact.clone();
        let pr = progress.clone();
        let worker_guard=guard.clone();
        handles.push(thread::spawn(move || {
            download_range_part_v1(c, a, path, start, end, pr, total, session_start, started, worker_guard)
        }));
    }
    let mut failure = None;
    for handle in handles {
        let result = handle.join()
            .map_err(|_| "model_range_worker_panicked".to_string())
            .and_then(|result| result);
        if let Err(error) = result {
            if failure.is_none() { failure = Some(error); }
        }
    }
    if let Some(error) = failure { return Err(error); }

    guard.check()?;
    let ordered = parts.into_iter().map(|(p, _, _)| p).collect::<Vec<_>>();
    storage192::check_write(root,total)?;
    let installed = assemble_verified_model_v1(
        root,
        artifact,
        &prefix,
        &ordered,
        total,
        started,
        session_start,
        guard,
    ).inspect_err(|_|{let _=fs::remove_file(&assembly);})?;
    let _ = fs::remove_file(&manifest);
    #[cfg(target_os = "windows")]
    if newly_managed && !guard.controlled() {
        crate::core::windows_model_retirement_v177::record_new_download(root, artifact);
    }
    #[cfg(target_os = "macos")]
    if newly_managed && !guard.controlled() {
        crate::core::macos_model_retirement_v177::record_new_download(root, artifact);
    }
    Ok(installed)
}

pub(crate) fn bind_signed_recommendation_v1(
    recommendation: &mut ModelRecommendationV1,
    definitions: &[crate::core::signed_model_registry::SignedModelDefinitionV1],
    ram_bytes: u64,
) -> Result<(), String> {
    if recommendation.runtime != "llama.cpp" || recommendation.download_blocked {
        return Err("provisioning_runtime_or_download_blocked".into());
    }
    let mut names = std::collections::HashSet::new();
    for file in &mut recommendation.files {
        if !names.insert(file.filename.to_ascii_lowercase()) {
            return Err("provisioning_duplicate_filename".into());
        }
        let matches = definitions.iter().filter(|d| d.runtime == "llama.cpp"
            && ram_bytes >= u64::from(d.min_ram_gb)*1024*1024*1024
            && file.model_id.as_ref().map_or(true, |id| id == &d.selected_model || id == &d.artifact_id))
            .flat_map(|d| d.artifacts.iter())
            .filter(|a| a.filename == file.filename && a.artifact_role == file.artifact_role
                && a.sha256.eq_ignore_ascii_case(&file.sha256)).collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err("provisioning_signed_artifact_identity_mismatch".into());
        }
        file.download_url = matches[0].download_url.clone();
    }
    Ok(())
}

fn idle_file_hash_v1(path:&Path,guard:&DownloadGuardV1)
    ->Result<Option<String>,String>{
    guard.check()?;
    match fs::symlink_metadata(path){
        Ok(m) if m.file_type().is_file()=>guard.hash(path).map(Some),
        Ok(_)=>Err("idle_artifact_not_regular_file".into()),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(None),
        Err(e)=>Err(e.to_string()),
    }
}

fn idle_stage_dir_v1(path:&Path)->Result<(),String>{
    match fs::create_dir(path){
        Ok(())=>{},
        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{},
        Err(e)=>return Err(e.to_string()),
    }
    if !fs::symlink_metadata(path).map_err(|e|e.to_string())?
        .file_type().is_dir(){
        return Err("idle_stage_directory_invalid".into());
    }
    Ok(())
}

pub(crate) struct StagedModelPackV1{
    root:PathBuf,
    recommendation:ModelRecommendationV1,
    paths:Vec<PathBuf>,
}

fn bind_idle_pack_v1(
    recommendation:&mut ModelRecommendationV1,
    registry:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    ram:u64,
)->Result<(),String>{
    let now=std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map_err(|_|"registry_clock_invalid")?.as_secs();
    if registry.payload.expires_at_unix<=now{
        return Err("idle_registry_expired".into());
    }
    bind_signed_recommendation_v1(recommendation,&registry.payload.models,ram)?;
    for artifact in &recommendation.files{
        let name=&artifact.filename;
        if !name.to_ascii_lowercase().ends_with(".gguf")
            || name.starts_with('.')
            || !name.bytes().all(|b|b.is_ascii_alphanumeric()||b"._-".contains(&b)){
            return Err("idle_artifact_filename_invalid".into());
        }
        if (cfg!(target_os="windows") && registry.payload.windows_model_retirements_v177
            .iter().any(|r|r.artifact_sha256.eq_ignore_ascii_case(&artifact.sha256)))
            || (cfg!(target_os="macos") && registry.payload.macos_model_retirements_v177
            .iter().any(|r|r.artifact_sha256.eq_ignore_ascii_case(&artifact.sha256))){
            return Err("idle_artifact_retired".into());
        }
    }
    Ok(())
}

pub(crate) fn idle_text_definition_allowed_v1(
    d:&crate::core::signed_model_registry::SignedModelDefinitionV1,
    registry:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    ram:u64,
)->bool{
    d.runtime=="llama.cpp" && !d.experimental
        && d.vision_capability.is_none() && d.selected_model!="lfm3:1.7b"
        && d.capability.starts_with("Neural-Inference")
        && ram>=u64::from(d.min_ram_gb)*1024*1024*1024
        && d.artifacts.len()==1 && d.artifacts[0].artifact_role=="model"
        && !(cfg!(target_os="windows") && registry.payload.windows_model_retirements_v177
            .iter().any(|r|r.artifact_sha256.eq_ignore_ascii_case(&d.artifacts[0].sha256)))
        && !(cfg!(target_os="macos") && registry.payload.macos_model_retirements_v177
            .iter().any(|r|r.artifact_sha256.eq_ignore_ascii_case(&d.artifacts[0].sha256)))
}

pub(crate) fn select_idle_refresh_target_v1(
    rec:&ModelRecommendationV1,
    registry:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    current:&str,ram:u64,
)->Result<(crate::core::signed_model_registry::SignedModelDefinitionV1,
    Option<ModelRecommendationV1>),String>{
    let mut selected=registry.payload.models.iter().find(|d|
        d.selected_model==current && idle_text_definition_allowed_v1(d,registry,ram))
        .ok_or("idle_current_model_not_approved")?;
    let mut package=None;
    if rec.should_download && !rec.download_blocked && rec.runtime=="llama.cpp"{
        for d in &registry.payload.models{
            if !idle_text_definition_allowed_v1(d,registry,ram){continue;}
            if (std::cmp::Reverse(d.tier),d.priority,&d.selected_model)
                >=(std::cmp::Reverse(selected.tier),selected.priority,&selected.selected_model){
                continue;
            }
            let a=&d.artifacts[0];
            let matches=rec.files.iter().filter(|f|
                f.filename==a.filename && f.artifact_role=="model"
                && f.sha256.eq_ignore_ascii_case(&a.sha256)
                && f.model_id.as_ref().map_or(true,|id|
                    id==&d.selected_model||id==&d.artifact_id)).collect::<Vec<_>>();
            if matches.len()!=1{continue;}
            let mut candidate=rec.clone();
            candidate.model_id=d.selected_model.clone();
            candidate.capability=Some(d.capability.clone());
            candidate.files=vec![(*matches[0]).clone()];
            bind_idle_pack_v1(&mut candidate,registry,ram)?;
            selected=d;
            package=Some(candidate);
        }
    }
    Ok((selected.clone(),package))
}

pub(crate) fn stage_idle_model_pack_v1(
    mut recommendation:ModelRecommendationV1,
    registry:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    ram:u64,cancel:Arc<AtomicBool>,
)->Result<StagedModelPackV1,String>{
    let guard=DownloadGuardV1(Some(cancel));
    guard.check()?;
    bind_idle_pack_v1(&mut recommendation,registry,ram)?;
    let root=model_root_v1();
    fs::create_dir_all(&root).map_err(|e|e.to_string())?;
    let root=fs::canonicalize(root).map_err(|e|e.to_string())?;
    let staging=root.join("_downloads");
    idle_stage_dir_v1(&staging)?;
    let http=Client::builder().https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build().map_err(|e|e.to_string())?;
    let budget=storage192::batch(&root,&http,&recommendation.files,true,recommendation.should_download,&guard)?;
    let mut paths=Vec::new();
    for artifact in &recommendation.files{
        guard.check()?;
        let existing=root.join(&artifact.filename);
        if let Some(hash)=idle_file_hash_v1(&existing,&guard)?{
            if !hash.eq_ignore_ascii_case(&artifact.sha256){
                return Err("idle_existing_model_conflict".into());
            }
            paths.push(existing);
            continue;
        }
        if !recommendation.should_download{
            return Err("idle_download_not_authorized".into());
        }
        let dir=staging.join(artifact.sha256.to_ascii_lowercase());
        idle_stage_dir_v1(&dir)?;
        for entry in fs::read_dir(&dir).map_err(|e|e.to_string())?{
            if !entry.map_err(|e|e.to_string())?.file_type()
                .map_err(|e|e.to_string())?.is_file(){
                return Err("idle_stage_entry_invalid".into());
            }
        }
        paths.push(download_sized_artifact_v190(&http,&dir,artifact,&guard,Some(budget.expected(artifact)?))?);
    }
    guard.check()?;
    Ok(StagedModelPackV1{root,recommendation,paths})
}

fn publish_idle_file_v1(source:&Path,dest:&Path,sha:&str,
    guard:&DownloadGuardV1)->Result<bool,String>{
    if let Some(hash)=idle_file_hash_v1(dest,guard)?{
        return if hash.eq_ignore_ascii_case(sha){Ok(false)}
            else{Err("idle_existing_model_conflict".into())};
    }
    if !idle_file_hash_v1(source,guard)?.is_some_and(|h|h.eq_ignore_ascii_case(sha)){
        return Err("idle_staged_artifact_hash_mismatch".into());
    }
    guard.check()?;
    fs::hard_link(source,dest).map_err(|_|"idle_atomic_no_replace_failed")?;
    Ok(true)
}

pub(crate) fn publish_idle_model_pack_v1(
    pack:&StagedModelPackV1,
    fresh:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    ram:u64,cancel:Arc<AtomicBool>,
)->Result<Vec<PathBuf>,String>{
    let guard=DownloadGuardV1(Some(cancel));
    let mut recommendation=pack.recommendation.clone();
    bind_idle_pack_v1(&mut recommendation,fresh,ram)?;
    if pack.paths.len()!=recommendation.files.len()
        || fs::canonicalize(model_root_v1()).map_err(|e|e.to_string())?!=pack.root{
        return Err("idle_staged_pack_identity_mismatch".into());
    }
    let mut installed=Vec::new();
    for (artifact,source) in recommendation.files.iter().zip(&pack.paths){
        guard.check()?;
        let dest=pack.root.join(&artifact.filename);
        let created=publish_idle_file_v1(source,&dest,&artifact.sha256,&guard)?;
        #[cfg(target_os="windows")]
        if created{
            crate::core::windows_model_retirement_v177::record_new_download(&pack.root,artifact);
        }
        #[cfg(target_os="macos")]
        if created{
            crate::core::macos_model_retirement_v177::record_new_download(&pack.root,artifact);
        }
        let _=created;
        if source!=&dest && source.exists(){
            fs::remove_file(source).map_err(|e|e.to_string())?;
        }
        installed.push(dest);
    }
    guard.check()?;
    Ok(installed)
}

pub fn provision_recommendation_v1(
    recommendation: &ModelRecommendationV1,
) -> Result<Vec<PathBuf>, String> {
    if blocked_large_model_v1(recommendation) {
        return Err("large_model_auto_download_blocked".into());
    }

    let root = model_root_v1();

    if !recommendation.should_download {
        let ready = recommendation
            .files
            .iter()
            .all(|file| verify_model_artifact_v1(&root, file));

        if !ready {
            return Err("recommended_model_not_ready".into());
        }

        return Ok(recommendation
            .files
            .iter()
            .map(|file| root.join(&file.filename))
            .collect());
    }

    let client = Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(7200))
        .build()
        .map_err(|e| format!("model_download_client_failed:{e}"))?;

    let guard=DownloadGuardV1::default();
    let budget=storage192::batch(&root,&client,&recommendation.files,false,true,&guard)?;
    let mut paths = Vec::new();

    for artifact in &recommendation.files {
        paths.push(download_sized_artifact_v190(&client,&root,artifact,&guard,Some(budget.expected(artifact)?))?);
    }

    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn controlled_publication_preserves_existing_model(){
        let root=env::temp_dir().join(format!("swarm-stage-{}",uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let staged=root.join("staged.gguf");
        let installed=root.join("installed.gguf");
        fs::write(&staged,b"new model").unwrap();
        fs::write(&installed,b"old model").unwrap();
        let cancel=Arc::new(AtomicBool::new(false));
        let guard=DownloadGuardV1(Some(cancel.clone()));
        let sha=guard.hash(&staged).unwrap();
        assert!(publish_idle_file_v1(&staged,&installed,&sha,&guard).is_err());
        assert_eq!(fs::read(&installed).unwrap(),b"old model");
        fs::remove_file(&installed).unwrap();
        cancel.store(true,AtomicOrdering::Release);
        assert!(publish_idle_file_v1(&staged,&installed,&sha,&guard).is_err());
        assert!(!installed.exists());
        cancel.store(false,AtomicOrdering::Release);
        assert!(publish_idle_file_v1(&staged,&installed,&sha,&guard).unwrap());
        assert!(!publish_idle_file_v1(&staged,&installed,&sha,&guard).unwrap());
        assert_eq!(fs::read(&installed).unwrap(),b"new model");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn signed_provisioning_rejects_unapproved_artifacts() {
        let sha = "a".repeat(64);
        let definition = serde_json::from_value::<crate::core::signed_model_registry::SignedModelDefinitionV1>(json!({
            "selectedModel":"test:7b","artifactId":"test","capability":"Neural-Inference-7B",
            "tier":3,"runtime":"llama.cpp","minRamGb":16,"defaultCtx":4096,
            "defaultMaxTokens":512,"allowedMaxTokens":4096,"experimental":false,
            "priority":1,"quantization":"Q4_K_M","patterns":["*.gguf"],
            "artifacts":[{"artifactRole":"model","filename":"test.gguf",
                "downloadUrl":"https://approved.example/test.gguf","sha256":sha}]
        })).unwrap();
        let mut r = ModelRecommendationV1 {
            model_id:"test:7b".into(),capability:None,runtime:"llama.cpp".into(),
            level:3,should_download:true,download_blocked:false,
            files:vec![ModelArtifactV1{model_id:Some("test:7b".into()),
                filename:"test.gguf".into(),download_url:"https://other.example/test.gguf".into(),
                sha256:"a".repeat(64),artifact_role:"model".into()}],
        };
        let defs = [definition];
        let ram = 32u64*1024*1024*1024;
        assert!(bind_signed_recommendation_v1(&mut r,&defs,ram).is_ok());
        assert_eq!(r.files[0].download_url,"https://approved.example/test.gguf");
        assert!(bind_signed_recommendation_v1(&mut r,&defs,1).is_err());
        r.files[0].sha256 = "b".repeat(64);
        assert!(bind_signed_recommendation_v1(&mut r,&defs,ram).is_err());
    }

    #[test]
    fn parses_multi_file_pack_and_requires_sha() {
        let sha = "a".repeat(64);

        let value = json!({
            "shouldDownload": true,
            "recommendedModel": {
                "id": "qwen2.5:14b",
                "capability": "Neural-Inference-14B",
                "runtime": "llama.cpp",
                "files": [
                    {
                        "filename": "general.gguf",
                        "downloadUrl": "https://api.edgeswarm.io/models/general.gguf",
                        "sha256": sha
                    },
                    {
                        "filename": "coder.gguf",
                        "downloadUrl": "https://api.edgeswarm.io/models/coder.gguf",
                        "sha256": "b".repeat(64)
                    }
                ]
            }
        });

        let parsed = parse_model_recommendation_v1(&value).unwrap();

        assert_eq!(parsed.files.len(), 2);
        assert!(parsed.should_download);
        assert_eq!(
            parsed.files[0].artifact_role,
            "model"
        );
    }

    #[test]
    fn parses_projector_artifact_role_v171() {
        let value = json!({
            "shouldDownload": true,
            "recommendedModel": {
                "id": "vision-test",
                "capability":
                    "Vision-Inference-27B",
                "runtime": "llama.cpp",
                "files": [
                    {
                        "modelId": "vision-test",
                        "filename": "model.gguf",
                        "downloadUrl":
                            "https://api.edgeswarm.io/models/model.gguf",
                        "sha256": "a".repeat(64),
                        "artifactRole": "model"
                    },
                    {
                        "modelId": "vision-test",
                        "filename": "mmproj.gguf",
                        "downloadUrl":
                            "https://api.edgeswarm.io/models/mmproj.gguf",
                        "sha256": "b".repeat(64),
                        "artifactRole":
                            "vision_projector"
                    }
                ]
            }
        });

        let parsed =
            parse_model_recommendation_v1(
                &value,
            )
            .unwrap();

        assert_eq!(parsed.files.len(), 2);

        assert_eq!(
            parsed.files[0].artifact_role,
            "model"
        );

        assert_eq!(
            parsed.files[1].artifact_role,
            "vision_projector"
        );
    }

    #[test]
    fn accepts_backend_blocked_large_model_v171() {
        let value = json!({
            "shouldDownload": false,
            "recommendedModel": {
                "id":
                    "nemotron3.5-super-vl:120b-a12b",
                "capability":
                    "Neural-Inference-70B-Plus",
                "level": 6,
                "downloadBlocked": true,
                "files": []
            }
        });

        let parsed =
            parse_model_recommendation_v1(
                &value,
            )
            .unwrap();

        assert!(parsed.download_blocked);
        assert!(parsed.files.is_empty());
        assert!(!parsed.should_download);
    }

    #[test]
    fn accepts_deterministic_recommendation_without_files() {
        let value = json!({
            "shouldDownload": false,
            "recommendedModel": {
                "id": "edgeswarm-level1-deterministic",
                "capability": "Deterministic-Only",
                "level": 1,
                "files": []
            }
        });

        let parsed = parse_model_recommendation_v1(&value).unwrap();
        assert!(parsed.files.is_empty());
        assert!(!parsed.should_download);
    }

    #[test]
    fn rejects_missing_sha_and_unsafe_filename() {
        let missing_sha = json!({
            "recommendedModel": {
                "id": "qwen2.5:3b",
                "filename": "model.gguf",
                "downloadUrl": "https://api.edgeswarm.io/models/model.gguf"
            }
        });

        assert!(parse_model_recommendation_v1(&missing_sha).is_err());

        let unsafe_name = json!({
            "recommendedModel": {
                "id": "qwen2.5:3b",
                "filename": "../model.gguf",
                "downloadUrl": "https://api.edgeswarm.io/models/model.gguf",
                "sha256": "a".repeat(64)
            }
        });

        assert!(parse_model_recommendation_v1(&unsafe_name).is_err());
    }
}

pub(crate) fn approved_engine_profile_v190<'a>(
    rec:&ModelRecommendationV1,
    registry:&'a crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
)->Result<&'a crate::runtime::engine_profile_v190::EngineProfileV190,String>{
    let now=std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_|"engine_registry_clock_invalid")?.as_secs();
    if rec.download_blocked||registry.payload.expires_at_unix<=now{
        return Err("engine_recommendation_not_authorized".into());
    }
    let profile=registry.payload.engine_profiles_v190.iter()
        .find(|p|p.selected_model==rec.model_id
            &&p.engine==rec.runtime
            &&rec.capability.as_deref()==Some(p.capability.as_str())
            &&p.for_this_host())
        .ok_or("recommended_engine_profile_not_signed")?;
    profile.validate()?;
    #[cfg(windows)]
    {
        profile.require_production_v190()?;
        if (rec.level!=0 && rec.level!=5) || !rec.files.is_empty() {
            return Err("windows_engine_recommendation_mismatch".into());
        }
    }
    Ok(profile)
}

pub(crate) fn engine_pack_root_v190(
    profile:&crate::runtime::engine_profile_v190::EngineProfileV190,
)->Result<PathBuf,String>{
    let identity=serde_json::to_vec(profile)
        .map_err(|_|"engine_profile_identity_failed")?;
    let digest=crate::core::node_control_wire_v1::digest(&identity);
    Ok(fs::canonicalize(model_root_v1())
        .map_err(|_|"engine_model_root_missing")?
        .join("_engine_packs_v190").join(digest).join("payload"))
}

#[cfg(target_os="linux")]
fn private_engine_directory_v190(path:&Path)->Result<(),String>{
    use std::os::unix::fs::{DirBuilderExt,PermissionsExt};
    match fs::DirBuilder::new().mode(0o700).create(path){
        Ok(())=>{},
        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{},
        Err(e)=>return Err(e.to_string()),
    }
    let meta=fs::symlink_metadata(path).map_err(|e|e.to_string())?;
    if !meta.file_type().is_dir()||meta.permissions().mode()&0o077!=0{
        return Err("engine_package_directory_not_private".into());
    }
    Ok(())
}

#[cfg(windows)]
fn private_engine_directory_v190(path:&Path)->Result<(),String>{
    use std::os::windows::fs::MetadataExt;
    match fs::create_dir(path){
        Ok(())=>{},
        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{},
        Err(e)=>return Err(e.to_string()),
    }
    let meta=fs::symlink_metadata(path).map_err(|e|e.to_string())?;
    // Reject junctions, mount points and symlinks, including dangling links.
    if !meta.is_dir()||meta.file_attributes()&0x400!=0{
        return Err("engine_package_directory_invalid".into());
    }
    Ok(())
}

#[cfg(any(target_os="linux",windows))]
pub(crate) fn stage_engine_pack_v190(
    rec:&ModelRecommendationV1,
    registry:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    cancel:Arc<AtomicBool>,
)->Result<PathBuf,String>{
    #[cfg(target_os="linux")]
    use std::os::unix::fs::PermissionsExt;
    let guard=DownloadGuardV1(Some(cancel));
    guard.check()?;
    let profile=approved_engine_profile_v190(rec,registry)?;
    #[cfg(windows)]
    if !crate::core::controlled_execution_v1::enabled(){
        return Err("windows_engine_control_required".into());
    }
    profile.require_resources()?;
    fs::create_dir_all(model_root_v1()).map_err(|e|e.to_string())?;
    let payload=engine_pack_root_v190(profile)?;
    let pack=payload.parent().ok_or("engine_pack_parent_missing")?;
    private_engine_directory_v190(pack.parent().ok_or("engine_store_missing")?)?;
    private_engine_directory_v190(pack)?;
    private_engine_directory_v190(&payload)?;

    let lockpath=pack.join("download.lock");
    match fs::symlink_metadata(&lockpath){
        Ok(meta) if meta.file_type().is_file()=>{},
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
        _=>return Err("engine_package_lock_invalid".into()),
    }
    let lock=OpenOptions::new().read(true).write(true).create(true)
        .open(lockpath).map_err(|e|e.to_string())?;
    fs2::FileExt::try_lock_exclusive(&lock)
        .map_err(|_|"engine_package_busy")?;

    let files=profile.runtime_files.iter().chain(&profile.model_files);
    let mut missing=0u64;
    let mut largest=0u64;
    for f in files.clone(){
        if !payload.join(&f.path).exists(){
            missing=missing.checked_add(f.bytes).ok_or("engine_size_overflow")?;
            largest=largest.max(f.bytes);
        }
    }
    let _budget=storage192::engine(pack,missing,largest)?;
    if missing>0{
        let required=missing.checked_add(largest)
            .and_then(|v|v.checked_add(1024*1024*1024))
            .ok_or("engine_disk_budget_overflow")?;
        if fs2::available_space(pack).map_err(|e|e.to_string())?<required{
            return Err("engine_package_insufficient_disk".into());
        }
    }

    let cache=pack.join("downloads");
    private_engine_directory_v190(&cache)?;
    let http=Client::builder().https_only(true).no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build().map_err(|e|e.to_string())?;

    for (index,f) in files.enumerate(){
        guard.check()?;
        approved_engine_profile_v190(rec,registry)?;
        let dest=payload.join(&f.path);
        let mut dir=payload.clone();
        let components=f.path.split('/').collect::<Vec<_>>();
        for component in &components[..components.len()-1]{
            dir.push(component);
            private_engine_directory_v190(&dir)?;
        }
        if let Some(hash)=idle_file_hash_v1(&dest,&guard)?{
            if !hash.eq_ignore_ascii_case(&f.sha256)
                ||fs::metadata(&dest).map_err(|e|e.to_string())?.len()!=f.bytes{
                return Err("engine_existing_artifact_conflict".into());
            }
            continue;
        }
        if !rec.should_download{
            return Err("engine_download_not_authorized".into());
        }
        let url=f.download_url.clone().ok_or("engine_download_url_missing")?;
        let source_dir=cache.join(index.to_string());
        private_engine_directory_v190(&source_dir)?;
        for entry in fs::read_dir(&source_dir).map_err(|e|e.to_string())?{
            if !entry.map_err(|e|e.to_string())?.file_type()
                .map_err(|e|e.to_string())?.is_file(){
                return Err("engine_download_entry_invalid".into());
            }
        }
        let artifact=ModelArtifactV1{
            model_id:Some(profile.selected_model.clone()),
            filename:"payload.bin".into(),
            download_url:url,sha256:f.sha256.to_ascii_lowercase(),
            artifact_role:"engine-payload".into(),
        };
        let source=download_sized_artifact_v190(
            &http,&source_dir,&artifact,&guard,Some(f.bytes))?;
        if fs::metadata(&source).map_err(|e|e.to_string())?.len()!=f.bytes{
            return Err("engine_download_size_mismatch".into());
        }
        guard.check()?;
        #[cfg(target_os="linux")]
        fs::set_permissions(&source,fs::Permissions::from_mode(
            if f.executable{0o500}else{0o400})).map_err(|e|e.to_string())?;
        fs::hard_link(&source,&dest).map_err(|_|"engine_publish_no_replace_failed")?;
        // Only drop the just-published duplicate staging name.
        fs::remove_file(&source).map_err(|_|"storage192_engine_staging_cleanup")?;
    }
    guard.check()?;
    approved_engine_profile_v190(rec,registry)?;
    Ok(payload)
}

pub(crate) fn select_legacy_return_target_v190(
    rec:&ModelRecommendationV1,
    registry:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    state:&crate::core::NodeState,
)->Result<(crate::core::signed_model_registry::SignedModelDefinitionV1,
    Option<ModelRecommendationV1>),String>{
    let ram=state.hardware.total_memory_bytes;
    if rec.runtime!="llama.cpp"||rec.download_blocked{
        return Err("engine_return_recommendation_invalid".into());
    }
    let candidates=registry.payload.models.iter().filter(|d|
        idle_text_definition_allowed_v1(d,registry,ram)
        &&rec.capability.as_deref().map_or(true,|c|c==d.capability)
        &&rec.files.iter().any(|f|
            f.filename==d.artifacts[0].filename
            &&f.sha256.eq_ignore_ascii_case(&d.artifacts[0].sha256)
            &&f.artifact_role=="model"))
        .collect::<Vec<_>>();
    let d=candidates.iter().copied().find(|d|
        d.selected_model==rec.model_id||d.artifact_id==rec.model_id)
        .or_else(||if candidates.len()==1{Some(candidates[0])}else{None})
        .ok_or("engine_return_signed_model_missing")?;
    let ready=state.models.iter().any(|m|m.selected_model==d.selected_model
        &&m.runtime=="llama.cpp"&&m.status=="ready"
        &&m.capacity_status==crate::core::capacity::CapacityStatus::Certified
        &&m.certified_concurrency.unwrap_or(0)>0);
    if ready{return Ok((d.clone(),None));}
    if !rec.should_download{return Err("engine_return_download_not_approved".into());}
    let mut pack=rec.clone();
    pack.model_id=d.selected_model.clone();
    pack.capability=Some(d.capability.clone());
    pack.files.retain(|f|f.filename==d.artifacts[0].filename);
    bind_idle_pack_v1(&mut pack,registry,ram)?;
    Ok((d.clone(),Some(pack)))
}

#[test]
fn level_four_pack_binds_both_exact_artifacts_v191() {
    let mut defs = Vec::new();
    let mut files = Vec::new();
    for (id,name,hash) in [("qwen2.5:14b","general","a"),("qwen2.5-coder:14b","coder","b")] {
        let filename=format!("{name}.gguf");
        let sha=hash.repeat(64);
        defs.push(serde_json::from_value(serde_json::json!({
            "selectedModel":id,"artifactId":name,"capability":"Neural-Inference-14B",
            "tier":4,"runtime":"llama.cpp","minRamGb":16,"defaultCtx":4096,
            "defaultMaxTokens":512,"allowedMaxTokens":4096,"experimental":false,
            "priority":1,"quantization":"Q4_K_M","patterns":[filename],
            "artifacts":[{"artifactRole":"model","filename":filename,
                "downloadUrl":format!("https://example.invalid/{filename}"),"sha256":sha}]
        })).unwrap());
        files.push(ModelArtifactV1{model_id:Some(id.to_owned()),filename,
            download_url:String::new(),sha256:sha,artifact_role:"model".into()});
    }
    let mut rec=ModelRecommendationV1{model_id:"qwen2.5:14b".into(),
        capability:Some("Neural-Inference-14B".into()),runtime:"llama.cpp".into(),
        level:4,should_download:true,download_blocked:false,files};
    bind_signed_recommendation_v1(&mut rec,&defs,32<<30).unwrap();
    assert_ne!(rec.files[0].download_url,rec.files[1].download_url);
    rec.files[1].model_id=rec.files[0].model_id.clone();
    assert!(bind_signed_recommendation_v1(&mut rec,&defs,32<<30).is_err());
}

#[path="storage192.rs"]
pub(crate) mod storage192;
