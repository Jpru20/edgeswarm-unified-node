use crate::runtime::llama_process::resolve_cpu_llama_server_path_v1;
use crate::{
    adapters,
    core::{
        capacity::{CapacityCertificateV1, CapacityStatus},
        capacity_store::load_certificate,
        capacity_policy::CAPACITY_POLICY_VERSION_V2,
        certificate_match::{certificate_match_failures, CertificateMatchContext},
        model::ModelState,
        model_discovery::{discover_models, DiscoveredModelV1},
        model_fingerprint::resolve_model_fingerprint,
        model_registry::{
            effective_model_spec_v171,
            OUTPUT_LIMIT_POLICY_VERSION,
        },
    },
};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerModelStateV1 {
    pub selected_model: String,
    pub artifact_id: String,
    pub artifact_path: String,
    pub capability: String,
    pub tier: u8,
    pub runtime: String,
    pub runtime_version: String,
    pub acceleration: String,
    pub status: String,
    pub capacity_status: CapacityStatus,
    pub certified_concurrency: Option<u16>,
    #[serde(skip_serializing)]
    pub native_fit_v1:Option<crate::runtime::context_planner_v1::NativeFitEvidenceV1>,
    pub fingerprint_resolved: bool,
    pub fingerprint_cache_hit: Option<bool>,
    pub certificate_loaded: bool,
}

struct CertificationPolicyV1 {
    pack_id: &'static str,
    capacity_policy_version: &'static str,
    quantization: String,
}

fn certification_policy(
    selected_model: &str,
    capability: &str,
) -> Option<CertificationPolicyV1> {
    if !capability.starts_with(
        "Neural-Inference"
    ) {
        return None;
    }

    let quantization =
        effective_model_spec_v171(
            selected_model,
        )
        .map(|spec| {
            spec.quantization
        })
        .unwrap_or_else(|| {
            "Q4_K_M".to_string()
        });

    Some(CertificationPolicyV1 {
        pack_id:
            crate::core::certification_workload::
                NEURAL_REALWORLD_PACK_ID_V1,
        capacity_policy_version:
            CAPACITY_POLICY_VERSION_V2,
        quantization,
    })
}

fn resolve_runtime_version_v1(path: &Path) -> Result<String, String> {
    let mut command = Command::new(path);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let output = command
        .arg("--version")
        .output()
        .map_err(|e| format!("runtime_version_failed:{e}"))?;

    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    for line in text.lines() {
        if let Some((_, version)) = line.trim().split_once("version: ") {
            return Ok(version.trim().to_string());
        }
    }

    Err("runtime_version_not_found".into())
}

fn certificate_directory() -> Result<PathBuf, String> {
    let identity_path = adapters::identity_file_path();

    let parent = identity_path
        .parent()
        .ok_or_else(|| "identity_parent_missing".to_string())?;

    Ok(parent.join("capacity_certificates"))
}

fn load_certificates() -> Vec<CapacityCertificateV1> {
    let Ok(directory) = certificate_directory() else {
        return Vec::new();
    };

    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };

    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();

            if path.extension().and_then(|v| v.to_str()) != Some("json") {
                return None;
            }

            load_certificate(&path).ok()
        })
        .collect()
}

fn artifact_id(model: &DiscoveredModelV1) -> String {
    model
        .path
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or(&model.file_name)
        .to_string()
}

fn predates_windows_gpu_runtime_v1(app_version: &str) -> bool {
    let version = app_version.trim().trim_start_matches('v');

    let mut parts = version
        .split('.')
        .filter_map(|part| {
            let numeric = part
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>();

            numeric.parse::<u32>().ok()
        });

    let parsed = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );

    parsed < (1, 5, 18)
}

fn requires_windows_gpu_revalidation_v1(
    certificate_app_version: &str,
    certificate_acceleration: &str,
    detected_acceleration: &str,
) -> bool {
    cfg!(target_os = "windows")
        && certificate_acceleration == "cpu"
        && matches!(detected_acceleration, "cuda" | "vulkan")
        && predates_windows_gpu_runtime_v1(certificate_app_version)
}
pub fn resolve_per_model_states(
    model_root: &Path,
    runtime_path: &Path,
    installation_id: &str,
    acceleration: &str,
) -> Result<Vec<PerModelStateV1>, String> {
    resolve_with_evidence_v191(|| discover_models(model_root), runtime_path, installation_id, acceleration,
        crate::core::controlled_execution_v1::enabled(), |model| {
            let fp = resolve_model_fingerprint(&model.selected_model, &model.path, false)?;
            Ok((fp.sha256, fp.cache_hit))
        })
}

// Keep the release and local comparison on the same certificate matcher.
// The local comparison must never update the installed fingerprint cache.
fn resolve_with_evidence_v191(
    inventory: impl FnOnce() -> Vec<DiscoveredModelV1>,
    runtime_path: &Path,
    installation_id: &str,
    acceleration: &str,
    include_fitted: bool,
    fingerprint_of: impl Fn(&DiscoveredModelV1) -> Result<(String, bool), String>,
) -> Result<Vec<PerModelStateV1>, String> {
    let runtime_version = resolve_runtime_version_v1(runtime_path)?;
    let mut certificates=load_certificates();
    certificates.retain(|c|match c.native_fit_v1.as_ref(){
        Some(f)=>include_fitted
            &&c.benchmark_mode==crate::runtime::context_planner_v1::FIT_BENCHMARK_MODE_V1
            &&f.model_sha256==c.model_sha256&&f.valid(c.certified_concurrency),
        None=>c.benchmark_mode=="no_cache_prompt",
    });
    certificates.sort_by_key(|c|c.native_fit_v1.is_none());

    let mut states = Vec::new();

    for model in inventory() {
        let artifact_id = artifact_id(&model);

        let mut state = PerModelStateV1 {
        native_fit_v1:None,
            selected_model: model.selected_model.clone(),
            artifact_id: artifact_id.clone(),
            artifact_path: model.path.to_string_lossy().to_string(),
            capability: model.capability.clone(),
            tier: model.tier,
            runtime: model.runtime.clone(),
            runtime_version: runtime_version.clone(),
            acceleration: acceleration.into(),
            status: "installed_uncertified".into(),
            capacity_status: CapacityStatus::Uncertified,
            certified_concurrency: None,
            fingerprint_resolved: false,
            fingerprint_cache_hit: None,
            certificate_loaded: false,
        };

        let Some(policy) = certification_policy(
            &model.selected_model,
            &model.capability,
        ) else {
            states.push(state);
            continue;
        };

        let candidates: Vec<&CapacityCertificateV1> = certificates
            .iter()
            .filter(|certificate| {
                certificate.model_capability == model.capability.as_str()
                    && certificate.runtime == model.runtime.as_str()
                    && (certificate.certification_pack_id == policy.pack_id
                        || (certificate.model_capability == "Neural-Inference-3B"
                            && certificate.certification_pack_id
                                == crate::core::certification_workload::LEGACY_NEURAL_REALWORLD_PACK_ID_V1))
            })
            .collect();

        if candidates.is_empty() {
            states.push(state);
            continue;
        }

        let (model_sha, cache_hit) = match fingerprint_of(&model)
        {
            Ok(value) => value,
            Err(_) => {
                state.status = "revalidation_required".into();
                state.capacity_status = CapacityStatus::RevalidationRequired;
                states.push(state);
                continue;
            }
        };

        state.fingerprint_resolved = true;
        state.fingerprint_cache_hit = Some(cache_hit);

        let mut relevant_certificate_seen = false;

        for certificate in candidates {
            if certificate.model_sha256 != model_sha {
                continue;
            }

            relevant_certificate_seen = true;

            if requires_windows_gpu_revalidation_v1(
                &certificate.app_version,
                &certificate.acceleration,
                acceleration,
            ) {
                println!(
                    "WINDOWS_GPU_REVALIDATION_REQUIRED={} OLD_ACCELERATION={} NEW_ACCELERATION={}",
                    model.selected_model,
                    certificate.acceleration,
                    acceleration
                );

                state.status = "revalidation_required".into();
                state.capacity_status =
                    CapacityStatus::RevalidationRequired;

                continue;
            }

            state.certificate_loaded = true;

            let certificate_acceleration =
                if certificate.acceleration == acceleration
                    || certificate.acceleration == "cpu"
                {
                    certificate.acceleration.as_str()
                } else {
                    acceleration
                };
            let certificate_runtime_version =
                if certificate.acceleration == "cpu"
                    && acceleration != "cpu"
                {
                    let cpu_path =
                        resolve_cpu_llama_server_path_v1()
                            .ok();

                    let Some(cpu_path) = cpu_path else {
                        continue;
                    };

                    let Ok(version) = resolve_runtime_version_v1(&cpu_path) else {
                        continue;
                    };

                    version
                } else {
                    runtime_version.clone()
                };
            let context = CertificateMatchContext {
                installation_id,
                model_id: &artifact_id,
                model_sha256: &model_sha,
                model_capability: &model.capability,
                quantization:
                    policy.quantization.as_str(),
                runtime: &model.runtime,
                runtime_version: &certificate_runtime_version,
                acceleration: certificate_acceleration,
                certification_pack_id: certificate.certification_pack_id.as_str(),
                benchmark_mode:if certificate.native_fit_v1.is_some(){
                    crate::runtime::context_planner_v1::FIT_BENCHMARK_MODE_V1
                }else{"no_cache_prompt"},
                capacity_policy_version: policy.capacity_policy_version,
                output_limit_policy_version: OUTPUT_LIMIT_POLICY_VERSION,
            };

            let failures = certificate_match_failures(certificate, &context);

            if failures.is_empty() {
                state.acceleration = certificate.acceleration.clone();
                state.runtime_version = certificate.runtime_version.clone();
                state.status = "ready".into();
                state.capacity_status = CapacityStatus::Certified;
                state.certified_concurrency = Some(certificate.certified_concurrency);
                state.native_fit_v1=certificate.native_fit_v1.clone();

                break;
            }

            state.status = "revalidation_required".into();

            state.capacity_status = CapacityStatus::RevalidationRequired;
        }

        if !relevant_certificate_seen {
            state.status = "revalidation_required".into();

            state.capacity_status = CapacityStatus::RevalidationRequired;
        }

        states.push(state);
    }

    states.sort_by(|left, right| {
        left.selected_model
            .cmp(&right.selected_model)
            .then_with(|| {
                let left_rank = if left.status == "ready" { 0 } else { 1 };
                let right_rank = if right.status == "ready" { 0 } else { 1 };

                left_rank
                    .cmp(&right_rank)
                    .then_with(|| left.artifact_path.cmp(&right.artifact_path))
            })
    });

    states.dedup_by(|left, right| left.selected_model == right.selected_model);

    Ok(states)
}

impl From<&PerModelStateV1> for ModelState {
    fn from(state: &PerModelStateV1) -> Self {
        Self {
            selected_model: state.selected_model.clone(),
            model_id: state.artifact_id.clone(),
            capability: state.capability.clone(),
            tier: state.tier,
            runtime: state.runtime.clone(),
            acceleration: state.acceleration.clone(),
            status: state.status.clone(),
            capacity_status: state.capacity_status.clone(),
            certified_concurrency: state.certified_concurrency,
            native_fit_v1:state.native_fit_v1.clone(),
        }
    }
}

// Inspect the saved layout without acquiring a provider session, contacting a
// service, creating an identity, updating a fingerprint, or writing a certificate.
#[cfg(feature = "dev-tools")]
pub fn local_comparison_v191(
    path: &Path, selected: &str, acceleration: &str,
) -> Result<(crate::runtime::llama_process::LlamaProcessConfig, PerModelStateV1), String> {
    use crate::core::{identity::NodeIdentity, model_discovery::verify_installed_v191,
        signed_model_registry::signed_model_definition_v171};
    use crate::runtime::{context_planner_v1::native_fit_floor_v1,
        llama_process::runtime_acceleration_for_config_v1};
    let root = path.parent().ok_or("missing_models_directory")?;
    crate::core::model_discovery::require_probe_root_v191(root)?;
    let identity: NodeIdentity = serde_json::from_slice(
        &fs::read(adapters::identity_file_path()).map_err(|_| "installed_identity_unavailable")?
    ).map_err(|_| "installed_identity_invalid")?;
    if identity.installation_id.trim().is_empty() {
        return Err("installed_identity_missing".into());
    }
    let single = !cfg!(all(target_os = "macos", target_arch = "aarch64"));
    let checked = verify_installed_v191(root, selected, single)?;
    let d = signed_model_definition_v171(selected).ok_or("comparison_definition_missing")?;
    let [artifact] = d.artifacts.as_slice() else { return Err("expected_one_text_model".into()); };
    if d.experimental || d.vision_capability.is_some() || d.runtime != "llama.cpp"
        || artifact.artifact_role != "model" || root.join(&artifact.filename) != path {
        return Err("comparison_model_mismatch".into());
    }
    let cfg = crate::core::node_service::execution_config_for_certified_model_v1(
        path.to_str().ok_or("model_path_invalid")?.into(), acceleration, selected)?;
    if runtime_acceleration_for_config_v1(&cfg) != acceleration {
        return Err("comparison_backend_mismatch".into());
    }
    // Read both certificate formats for this isolated comparison. No control
    // scope is entered and no authority to accept assignments is conferred.
    let mut states = resolve_with_evidence_v191(|| vec![checked], &cfg.executable, &identity.installation_id,
        acceleration, true, |m| {
            if m.selected_model != selected || m.path != path {
                return Err("comparison_model_changed".into());
            }
            Ok((artifact.sha256.clone(), false))
        })?;
    if states.len() != 1 { return Err("comparison_inventory_changed".into()); }
    let m = states.remove(0);
    if m.selected_model != selected || m.status != "ready" || m.acceleration != acceleration
        || m.capacity_status != CapacityStatus::Certified || m.certified_concurrency.unwrap_or(0) == 0 {
        return Err(format!("comparison_certificate_unavailable:status={},loaded={},backend={}",
            m.status, m.certificate_loaded, m.acceleration));
    }
    if let Some(f) = m.native_fit_v1.as_ref() {
        let hw = if let Some((_, id)) = adapters::hardware_identity_override() { id }
            else if let Some((source, material)) = adapters::hardware_identity_material() {
                crate::core::hardware_identity::HardwareIdentity::from_material(&source, &material)?.hardware_id
            } else { return Err("comparison_hardware_identity_unavailable".into()); };
        if hw != f.hardware_id || native_fit_floor_v1(&d) != Some(f.minimum_per_slot)
            || f.threads != cfg.threads || f.gpu_layers != cfg.gpu_layers
            || f.runtime_sha256 != crate::core::certificate_match::sha256_file(&cfg.executable)? {
            return Err("comparison_fitted_identity_mismatch".into());
        }
    }
    Ok((cfg, m))
}

#[cfg(test)]
mod gpu_upgrade_tests {
    use super::*;

    #[test]
    fn pre_1518_versions_are_detected() {
        assert!(predates_windows_gpu_runtime_v1("1.5.17"));
        assert!(predates_windows_gpu_runtime_v1("1.5.16"));
        assert!(!predates_windows_gpu_runtime_v1("1.5.18"));
        assert!(!predates_windows_gpu_runtime_v1("1.6.0"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn old_cpu_certificate_requires_gpu_revalidation() {
        assert!(requires_windows_gpu_revalidation_v1(
            "1.5.17",
            "cpu",
            "vulkan",
        ));

        assert!(requires_windows_gpu_revalidation_v1(
            "1.5.17",
            "cpu",
            "cuda",
        ));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn fresh_cpu_fallback_certificate_remains_valid() {
        assert!(!requires_windows_gpu_revalidation_v1(
            "1.5.18",
            "cpu",
            "vulkan",
        ));

        assert!(!requires_windows_gpu_revalidation_v1(
            "1.5.18",
            "cpu",
            "cuda",
        ));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn accelerated_certificate_does_not_revalidate() {
        assert!(!requires_windows_gpu_revalidation_v1(
            "1.5.17",
            "vulkan",
            "vulkan",
        ));

        assert!(!requires_windows_gpu_revalidation_v1(
            "1.5.17",
            "cuda",
            "cuda",
        ));
    }
}