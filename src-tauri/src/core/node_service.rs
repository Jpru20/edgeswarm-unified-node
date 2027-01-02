#[path="rebalance192.rs"]
pub(crate) mod rebalance192;
#[cfg(any(target_os="linux",windows))]
#[path="node_service_engine_v190.rs"]
mod engine_v190;

use crate::core::{
    auth_client::SupabaseAuthClient,
    backend_client::DEFAULT_BACKEND_URL,
    deterministic_executor,
    model_discovery::discover_models,
    model_provisioning::{
        fetch_model_recommendation_v1, provision_recommendation_v1, set_model_download_stage_v1,
    },
    production_heartbeat::ProductionHeartbeatV1,
    production_inference::{ProductionLlamaClient, ProductionInferenceResult},
    production_task_http::{
        poll_once_with_limit_worker_v1, read_auth, send_heartbeat,
        send_stream_frame_with_retry, send_task_progress_with_retry,
        submit_with_retry,
    },
    real_capacity_certification::certify_model_path_v1,
    result_signing,
    task_client::{build_submit_result, GetJobsResponse, TaskEnvelope},
    wallet_account::DeviceWallet,
    wallet_client::WorkerWalletClient,
    wallet_identity::{select_wallet_row, WalletRowDecision},
    wallet_public_identity::WalletPublicIdentity,
    wallet_vault,
    web_retrieval_tool_v1::prepare_node_web_retrieval_v1,
    vision_asset_fetch_v1::{
        prepare_vision_assets_v1,
        PreparedVisionAssetsV1,
    },
    NodeState,
};
use crate::runtime::{managed_runtime_v1::ManagedRuntimeV1, multi_runtime_v1::Engine};
use crate::runtime::llama_process::{
    resolve_llama_server_path_v1, resolve_model_root_v1, resolve_cpu_llama_server_path_v1, runtime_acceleration_for_config_v1, LlamaProcessConfig,
};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use sysinfo::Disks;
use zeroize::{Zeroize, Zeroizing};

static NODE_SERVICE_LOGS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn node_service_log_buffer() -> &'static Mutex<Vec<String>> {
    NODE_SERVICE_LOGS.get_or_init(|| Mutex::new(Vec::new()))
}

fn push_node_service_log(line: String) {
    if let Ok(mut logs) = node_service_log_buffer().lock() {
        logs.push(line);

        if logs.len() > 200 {
            let excess = logs.len() - 200;
            logs.drain(0..excess);
        }
    }
}

pub fn clear_node_service_logs() {
    if let Ok(mut logs) = node_service_log_buffer().lock() {
        logs.clear();
    }
}

pub fn node_service_logs() -> Vec<String> {
    node_service_log_buffer()
        .lock()
        .map(|logs| logs.clone())
        .unwrap_or_default()
}

macro_rules! println {
    ($($arg:tt)*) => {{
        let line = format!($($arg)*);
        std::println!("{}", line);
        push_node_service_log(line);
    }};
}

#[cfg(any(test,all(windows,target_arch="x86_64"),all(target_os="macos",target_arch="aarch64")))]
#[path="desktop_pool_v191/mod.rs"]
mod desktop_pool_v191;

fn first_task(mut r: GetJobsResponse) -> Option<TaskEnvelope> {
    if !r.tasks.is_empty() {
        Some(r.tasks.remove(0))
    } else {
        r.task
    }
}

fn tasks_from_poll_v1(
    mut response: GetJobsResponse,
) -> Vec<TaskEnvelope> {
    if !response.tasks.is_empty() {
        return response.tasks;
    }

    response.task.take().into_iter().collect()
}

// SWARM_VISION_TASK_ADMISSION_V1
fn reject_invalid_task_admission_v171(
    http: &Client,
    auth_client: &SupabaseAuthClient,
    auth: &mut crate::core::production_task_http::LocalAuth,
    task: &TaskEnvelope,
    worker: &str,
    hardware: &str,
    private_key: &str,
) -> Result<bool, String> {
    if task.node_control_v1.is_some(){
        // Never submit an invalid controlled job through the legacy
        // vision/admission failure route.
        if !crate::core::controlled_execution_v1::enabled() ||
            crate::core::controlled_attempt_transport_v1::BoundAssignment::from_task(task.clone(),hardware).is_err(){
            return Ok(true);
        }
        return Ok(false);
    }
    let now_unix_v171 =
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "vision_admission_clock_invalid".to_string())?
            .as_secs();

    let validation_v171 =
        crate::core::vision_transport_v1::
            validate_vision_task_contract_v1(
                task.required_model.as_deref(),
                task.company_model.is_some(),
                task.vision_input.as_ref(),
                now_unix_v171,
            );

    match validation_v171 {
        Ok(()) => {
            if crate::core::vision_transport_v1::
                required_model_is_vision_v1(
                    task.required_model.as_deref()
                )
            {
                println!(
                    "VISION_TASK_ADMISSION=PASS taskId={}",
                    task.task_id_text()
                );
            }

            Ok(false)
        }

        Err(error_v171) => {
            println!(
                "VISION_TASK_ADMISSION=REJECT taskId={} error={}",
                task.task_id_text(),
                error_v171
            );

            let provider_email_v171 =
                auth.provider_email.clone();

            let reason_v171 =
                format!(
                    "vision_task_contract_rejected:{error_v171}"
                );

            let payload_v171 =
                failure_payload(
                    task,
                    &provider_email_v171,
                    worker,
                    hardware,
                    private_key,
                    &reason_v171,
                )?;

            let outcome_v171 =
                submit_with_retry(
                    http,
                    auth_client,
                    auth,
                    &payload_v171,
                    task.swct_result_ready_v170,
                )?;

            println!(
                "VISION_TASK_REJECTION_HTTP_STATUS={}",
                outcome_v171.status
            );

            Ok(true)
        }
    }
}

fn certified_concurrency_for_model_v1(
    state: &NodeState,
    selected_model: &str,
) -> u16 {
    state
        .models
        .iter()
        .find(|model| {
            model.selected_model == selected_model
                && model.status == "ready"
                && model.capacity_status
                    == crate::core::capacity::CapacityStatus::Certified
        })
        .and_then(|model| model.certified_concurrency)
        .unwrap_or(1)
        .max(1)
        .min(5)
}

fn apply_active_model_heartbeat_v1(
    heartbeat: &mut ProductionHeartbeatV1,
    state: &NodeState,
    selected_model: &str,
) -> Result<u16, String> {
    let model = state
        .models
        .iter()
        .find(|model| {
            model.selected_model == selected_model
                && model.status == "ready"
                && model.capacity_status
                    == crate::core::capacity::CapacityStatus::Certified
        })
        .ok_or_else(|| {
            format!(
                "active_certified_model_missing:{selected_model}"
            )
        })?;

    let concurrency = model
        .certified_concurrency
        .unwrap_or(1)
        .max(1)
        .min(5);

    heartbeat.model_id =
        Some(model.selected_model.clone());

    heartbeat.model_size_gb =
        crate::core::production_heartbeat::
            selected_model_size_gb_v1(
                selected_model
            );

    heartbeat.model_status =
        "ready".into();

    heartbeat.model_capability =
        Some(model.capability.clone());

    heartbeat.runtime =
        Some(model.runtime.clone());

    heartbeat.runtime_acceleration =
        model.acceleration.clone();

    heartbeat.concurrency_limit =
        concurrency;

    Ok(concurrency)
}

fn resolve_active_model_path_v1(selected_model: &str) -> Result<String, String> {
    let root = resolve_model_root_v1()?;

    let mut matches = discover_models(&root)
        .into_iter()
        .filter(|model| model.selected_model == selected_model)
        .collect::<Vec<_>>();

    matches.sort_by(|left, right| left.path.cmp(&right.path));

    let model = matches
        .into_iter()
        .next()
        .ok_or_else(|| format!("certified_model_artifact_missing:{selected_model}"))?;

    Ok(model.path.to_string_lossy().to_string())
}

// SWARM_SIGNED_VISION_PROJECTOR_RESOLUTION_V1
fn resolve_vision_projector_path_v171(
    selected_model: &str,
) -> Result<Option<std::path::PathBuf>, String> {
    let Some(artifact) =
        crate::core::signed_model_registry::
            signed_vision_projector_v171(
                selected_model
            )
    else {
        return Ok(None);
    };

    let root =
        resolve_model_root_v1()?;

    let path =
        root.join(
            &artifact.filename
        );

    if !path.is_file() {
        return Err(format!(
            "vision_projector_artifact_missing:{}",
            selected_model
        ));
    }

    let actual_sha =
        crate::core::lora_training::
            sha256_file_v1(
                &path
            )?;

    if !actual_sha
        .eq_ignore_ascii_case(
            &artifact.sha256
        )
    {
        return Err(format!(
            "vision_projector_sha256_mismatch:{}",
            selected_model
        ));
    }

    Ok(Some(path))
}

pub(crate) fn execution_config_for_certified_model_v1(
    model_path: String,
    certified_acceleration: &str,
    selected_model: &str,
) -> Result<LlamaProcessConfig, String> {
    let mut config = LlamaProcessConfig::for_model(model_path)?;

    #[cfg(target_os = "windows")]
    {
        match certified_acceleration {
            "cpu" => {
                config.executable = resolve_cpu_llama_server_path_v1()?;
                config.gpu_layers = 0;
            }
            "cuda" | "vulkan" => {
                let actual = runtime_acceleration_for_config_v1(&config);

                if actual != certified_acceleration {
                    return Err(format!(
                        "certified_runtime_acceleration_unavailable:expected={certified_acceleration}:actual={actual}"
                    ));
                }
            }
            _ => {}
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        if certified_acceleration == "cpu" {
            config.gpu_layers = 0;
        }
        let actual = runtime_acceleration_for_config_v1(&config);
        if actual != certified_acceleration {
            return Err(format!(
                "certified_runtime_acceleration_unavailable:expected={certified_acceleration}:actual={actual}"
            ));
        }
    }

    // LINUX_V174_SIGNED_VISION_PROJECTOR_RUNTIME
    // Text models remain unchanged. Certified Linux vision models
    // require their signed, checksum-verified projector on every
    // managed runtime start and model switch (including restoration).
    #[cfg(target_os = "linux")]
    if crate::core::model_registry::effective_model_spec_v171(
        selected_model
    )
    .and_then(|spec| spec.vision_capability)
    .is_some()
    {
        config.vision_projector_path = Some(
            resolve_vision_projector_path_v171(selected_model)?
                .ok_or_else(|| {
                    format!(
                        "vision_projector_signed_definition_missing:{selected_model}"
                    )
                })?,
        );
    }

    #[cfg(not(target_os = "linux"))]
    let _ = selected_model;

    Ok(config)
}
fn failure_payload(
    task: &TaskEnvelope,
    email: &str,
    worker: &str,
    hardware: &str,
    private_key: &str,
    reason: &str,
) -> Result<Value, String> {
    failure_payload_with_diagnostics_v176(
        task,email,worker,hardware,private_key,reason,None
    )
}

fn failure_payload_with_diagnostics_v176(
    task: &TaskEnvelope,
    email: &str,
    worker: &str,
    hardware: &str,
    private_key: &str,
    reason: &str,
    diagnostics: Option<Value>,
) -> Result<Value,String> {
    let output = json!({"error":reason}).to_string();

    let hash = Sha256::digest(output.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();

    let signature =
        result_signing::sign_result(&task.task_id_text(), 0, &hash, hardware, private_key)?;

    let mut envelope = json!({
        "fileHash": hash,
        "payload": {
            "taskId": task.task_id,
            "worker": worker,
            "providerEmail": email,
            "score": 0,
            "signature": signature,
            "hardwareId": hardware,
            "aiOutput": output,
            "status": "error",
            "latency_ms": 0,
            "requiredModel":
                task.required_model.clone().unwrap_or_default(),
            "modelIdUsed": task.selected_model.clone().unwrap_or_else(|| "unavailable".into()),
            "runtime": "llama.cpp",
            "runtimeAcceleration": "unknown"
        }
    });

    if let Some(details) = diagnostics {
        envelope["payload"]["inferenceFailureV176"] = details;
    }

    Ok(envelope)
}

fn buffered_answer_first_eligible_v1(
    task: &TaskEnvelope,
    active_model: Option<&str>,
    active_capability: Option<&str>,
) -> bool {
    let Some(contract) = task.tool_contract.as_ref()
        else { return false; };

    let Some(plan) = contract.node_owned_retrieval_v1.as_ref()
        else { return false; };

    plan.version == "node-owned-retrieval-v1"
        && contract.stage.as_deref() == Some("required")
        && (
            (plan.request_class.as_deref()==Some("lookup") &&
             plan.answer_shape.as_deref()==Some("single_fact"))
            ||
            (std::env::var("SWARM_NODE_COLLECTION_NATIVE_V1")
                .ok().as_deref().map_or(cfg!(any(target_os="windows", target_os="linux")), |v| v == "1") &&
             crate::core::node_local_collection_v1::
                LocalCollectionPlan::parse(
                    &plan.information_requirements.join("\n")
                ).is_some())
        )
        && task_adaptive_progress_reporting_v1(task)
        && !task_realtime_neural_streaming_v1(task)
        && task.dynamic_funding_v176.is_none()
        && task.selected_context_v1.is_none()
        && task.company_model.is_none()
        && task.vision_input.is_none()
        && active_model.is_some()
        && task.selected_model.as_deref() == active_model
        && active_capability.is_some()
        && task.required_model.as_deref() == active_capability
}

fn build_task_submit_payload(
    task: &TaskEnvelope,
    policy_prompt: &str,
    llama: Option<&ProductionLlamaClient>,
    vision_assets:
        Option<&PreparedVisionAssetsV1>,
    provider_email: &str,
    worker: &str,
    hardware: &str,
    private_key: &str,
    active_selected_model: Option<&str>,
    active_capability: Option<&str>,
    active_runtime: Option<&str>,
    runtime_acceleration: &str,
    stream_neural: bool,
    on_chunk: Option<&mut dyn FnMut(&str)>,
    funding_auth_v176: &crate::core::production_task_http::LocalAuth,
    funding_execution_id_v176: &str,
    funding_stop_v176: &Arc<AtomicBool>,
    prestarted_funding_v176: Option<&crate::core::dynamic_funding_v176::FundingSessionV176>,
    accepted_answer_v1: Option<ProductionInferenceResult>,
    controlled_fence_v1: Option<&AtomicBool>,
) -> Result<Value, String> {
    let deterministic_result_v176 = if task.dynamic_funding_v176.is_none() {
        deterministic_executor::execute(task)
    } else { None };
    if let Some(result) = deterministic_result_v176 {
        println!("DETERMINISTIC_EXECUTION_SUCCEEDED=true");
        println!("DETERMINISTIC_MODEL_ID={}", result.model_id_used);

        return serde_json::to_value(build_submit_result(
            task,
            &result.ai_output,
            provider_email,
            worker,
            hardware,
            private_key,
            result.latency_ms,
            result.model_id_used,
            "deterministic",
            "cpu",
        )?)
        .map_err(|_| "deterministic_result_payload_encode_failed".to_string());
    }

    let required = task.required_model.as_deref().unwrap_or("");
    let selected = task.selected_model.as_deref().unwrap_or("");

    let vision_required_v171 =
        required.starts_with(
            "Vision-Inference"
        );

    let runtime_supported =
        match (
            active_selected_model,
            active_capability
        ) {
            (
                Some(active_model),
                Some(active_capability),
            ) => {
                let selected_matches =
                    selected.is_empty()
                        || selected
                            == "tier:auto"
                        || selected
                            == active_model;

                let required_matches =
                    if vision_required_v171 {
                        crate::core::
                            model_registry::
                            effective_model_spec_v171(
                                active_model
                            )
                            .and_then(
                                |spec| {
                                    spec.vision_capability
                                }
                            )
                            .map(
                                |capability| {
                                    required
                                        == "Vision-Inference"
                                        || capability
                                            == required
                                }
                            )
                            .unwrap_or(
                                false
                            )
                    } else {
                        required
                            == active_capability
                            || required
                                == "Neural-Inference"
                    };

                required_matches
                    && selected_matches
            }

            _ => false,
        };

    if !runtime_supported {
        println!("TASK_SUPPORTED=false");
        return failure_payload(
            task,
            provider_email,
            worker,
            hardware,
            private_key,
            "unsupported_claimed_task",
        );
    }

    let llama = llama.ok_or_else(|| "neural_runtime_unavailable".to_string())?;

    // ADAPTIVE_EXECUTION_NODE_POLICY_V1
    let adaptive_execution_v1 =
        task_adaptive_neural_execution_v1(task);

    let effective_max_output_tokens_v1 =
        effective_output_budget_v176(task, adaptive_execution_v1);

    let adaptive_absolute_ceiling_ms_v1 =
        if adaptive_execution_v1 {
            task.execution_contract
                .as_ref()
                .and_then(|contract| {
                    contract.absolute_ceiling_ms
                })
        } else {
            None
        };

    if adaptive_execution_v1 {
        println!("ADAPTIVE_EXECUTION_ACTIVE=true");

        println!(
            "ADAPTIVE_BACKEND_OUTPUT_TOKEN_HINT={}",
            effective_max_output_tokens_v1
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unbounded".into())
        );

        println!(
            "ADAPTIVE_ABSOLUTE_CEILING_MS={}",
            adaptive_absolute_ceiling_ms_v1
                .unwrap_or(900_000)
        );
    }

    let inference_result = if let Some(result) = accepted_answer_v1 {
        if !buffered_answer_first_eligible_v1(
            task, active_selected_model, active_capability
        ) || result.finish_reason.as_deref() != Some("stop") {
            Err("node_owned_candidate_reuse_not_supported".into())
        } else {
            println!("NODE_OWNED_ACCEPTED_ANSWER_REUSED=true");
            println!("SECOND_ANSWER_INFERENCE=false");
            Ok(result)
        }
    } else if task.dynamic_funding_v176.is_some() {
        (|| {
            if !adaptive_execution_v1 || !stream_neural || vision_required_v171 ||
                effective_max_output_tokens_v1.is_some() || on_chunk.is_none() {
                return Err("funding_delivery_not_supported".to_string());
            }
            let local_funding = if prestarted_funding_v176.is_none() {
                Some(crate::core::dynamic_funding_v176::FundingSessionV176::start(
                    task, llama.funding_base_url_v176(), funding_auth_v176, hardware,
                    funding_execution_id_v176, funding_stop_v176, adaptive_absolute_ceiling_ms_v1,
                )?)
            } else { None };
            let funding = prestarted_funding_v176.or(local_funding.as_ref())
                .ok_or("funding_session_missing")?;
            let remaining = funding.remaining_ms()?;
            let result = llama.execute_customer_v176(
                &task.prompt, policy_prompt, None, true, Some(remaining),
                None, on_chunk, Some(funding),
            )?;
            funding.finish(&result.ai_output)?;
            Ok(result)
        })()
    } else if vision_required_v171 {
        let prepared = vision_assets
            .ok_or_else(|| "vision_assets_unavailable".to_string())?;

        println!("VISION_LOCAL_INFERENCE=true");
        println!("VISION_STREAMING=false");

        llama.execute_customer_v176(
            &task.prompt, policy_prompt,
            effective_max_output_tokens_v1,
            false,None,Some(&prepared.assets),None,None
        )
    } else if let Some(fence)=controlled_fence_v1 {
        llama.execute_customer_controlled_budget_v190(
            &task.prompt,policy_prompt,effective_max_output_tokens_v1,
            adaptive_absolute_ceiling_ms_v1,
            on_chunk.ok_or("controlled_stream_callback_missing")?,fence,
            task.execution_contract.as_ref().and_then(|c|c.context_derived_output_v190)==Some(true))
    } else {
        llama.execute_customer_v176(
            &task.prompt, policy_prompt,
            effective_max_output_tokens_v1,
            adaptive_execution_v1,
            adaptive_absolute_ceiling_ms_v1,
            None,
            if stream_neural { on_chunk } else { None },
            None,
        )
    };

    match inference_result {
        Ok(result) => {
            println!("INFERENCE_SUCCEEDED=true");
            println!("INFERENCE_LATENCY_MS={}", result.latency_ms);

            // Retain the signed answer contract. Usage/finish telemetry is
            // supplementary and must never redefine its signed content.
            let mut envelope = serde_json::to_value(build_submit_result(
                task,
                &result.ai_output,
                provider_email,
                worker,
                hardware,
                private_key,
                result.latency_ms,
                active_selected_model.ok_or_else(|| "active_model_missing".to_string())?,
                active_runtime.ok_or_else(|| "active_runtime_missing".to_string())?,
                runtime_acceleration,
            )?)
            .map_err(|_| "result_payload_encode_failed".to_string())?;

            if let Some(payload) = envelope.get_mut("payload").and_then(Value::as_object_mut) {
                // Missing token counters must not become fabricated zero usage.
                // The backend has an existing char-estimate fallback.
                if result.input_tokens > 0 {
                    payload.insert("input_tokens".into(), json!(result.input_tokens));
                }
                if result.output_tokens > 0 {
                    payload.insert("output_tokens".into(), json!(result.output_tokens));
                    payload.insert("tokens_generated".into(), json!(result.output_tokens));
                }
                if result.tokens_per_second.is_finite() && result.tokens_per_second > 0.0 {
                    payload.insert("tokens_per_second".into(), json!(result.tokens_per_second));
                }
                // Zero denotes the llama.cpp natural-stop path, not a zero-token budget.
                if result.max_tokens > 0 {
                    payload.insert("max_tokens".into(), json!(result.max_tokens));
                }
                payload.insert("token_count_method".into(), json!(result.token_count_method));
                let t = &result.runtime_telemetry_v176;
                for (key, value) in [
                    ("runtime_prompt_n", t.prompt_n),
                    ("runtime_cache_n", t.cache_n),
                    ("runtime_cached_tokens", t.cached_tokens),
                    ("runtime_first_content_ms", t.first_content_ms),
                    ("runtime_generation_n_ctx", t.context.generation_n_ctx),
                    ("runtime_n_ctx", t.context.runtime_n_ctx),
                    ("runtime_model_n_ctx_train", t.context.model_n_ctx_train),
                    ("runtime_total_slots", t.context.total_slots),
                ] {
                    if let Some(n) = value {
                        payload.insert(key.into(), json!(n));
                        println!("RUNTIME_TELEMETRY {key}={n}");
                    }
                }


                // Preserve actual runtime timings when available.
                if let Some(ms) = result.prompt_eval_ms {
                    payload.insert("prompt_eval_ms".into(), json!(ms));
                    println!("INFERENCE_PROMPT_EVAL_MS={ms}");
                }
                if let Some(ms) = result.generation_ms {
                    payload.insert("generation_ms".into(), json!(ms));
                    println!("INFERENCE_GENERATION_MS={ms}");
                }

                if let Some(reason) = result.finish_reason.as_ref() {
                    payload.insert("finish_reason".into(), json!(reason));
                }
            }
            println!("INFERENCE_FINISH_REASON={}", result.finish_reason.as_deref().unwrap_or("unknown"));
            println!("INFERENCE_OUTPUT_TOKENS={}", result.output_tokens);
            Ok(envelope)
        }
        Err(error) => {
            println!("INFERENCE_SUCCEEDED=false");
            let details =
                crate::core::production_inference::inference_failure_details_v176(&error);
            println!("INFERENCE_FAILURE_V176={details}");

            failure_payload_with_diagnostics_v176(
                task,
                provider_email,
                worker,
                hardware,
                private_key,
                "neural_inference_failed",
                Some(details),
            )
        }
    }
}

// ADAPTIVE_INTERNAL_STREAMING_V1
fn task_adaptive_neural_execution_v1(
    task: &TaskEnvelope,
) -> bool {
    let neural =
        task.required_model
            .as_deref()
            .map(|value| {
                value.starts_with(
                    "Neural-Inference"
                )
            })
            .unwrap_or(false);

    if !neural {
        return false;
    }

    task.execution_contract
        .as_ref()
        .and_then(|contract| {
            contract.version.as_deref()
        })
        .map(|version| {
            version.eq_ignore_ascii_case(
                "adaptive-execution-v1"
            )
        })
        .unwrap_or(false)
}

fn task_adaptive_progress_reporting_v1(
    task: &TaskEnvelope,
) -> bool {
    task_adaptive_neural_execution_v1(task)
        && task.execution_contract
            .as_ref()
            .and_then(|contract| {
                contract.progress_reporting
            })
            .unwrap_or(true)
}

// REALTIME_NEURAL_STREAM_CONTRACT_V1
fn task_realtime_neural_streaming_v1(task: &TaskEnvelope) -> bool {
    let neural = task
        .required_model
        .as_deref()
        .map(|value| value.starts_with("Neural-Inference"))
        .unwrap_or(false);

    if !neural {
        return false;
    }

    task.streaming_contract
        .as_ref()
        .and_then(|contract| contract.effective_mode.as_deref())
        .map(|mode| mode.eq_ignore_ascii_case("realtime"))
        .unwrap_or(false)
}

// TRANSIENT_NODE_TRANSPORT_RESILIENCE_V1
// Temporary infrastructure failures must not tear down an otherwise healthy
// node/runtime. Authentication, update, trust, and malformed-contract errors
// remain fail-closed.
fn transient_node_transport_error_v1(error: &str) -> bool {
    if matches!(
        error,
        "task_poll_network_failed" | "heartbeat_network_failed"
    ) {
        return true;
    }

    for prefix in ["task_poll_http_", "heartbeat_http_"] {
        if let Some(raw) = error.strip_prefix(prefix) {
            if let Ok(status) = raw.parse::<u16>() {
                return matches!(status, 408 | 425 | 429) || (500..=599).contains(&status);
            }
        }
    }

    false
}

#[cfg(test)]
#[test]
fn transient_node_transport_errors_are_classified_v1() {
    assert!(transient_node_transport_error_v1(
        "task_poll_network_failed"
    ));
    assert!(transient_node_transport_error_v1("task_poll_http_502"));
    assert!(transient_node_transport_error_v1("heartbeat_http_503"));
    assert!(transient_node_transport_error_v1("task_poll_http_429"));

    assert!(!transient_node_transport_error_v1("task_poll_http_401"));
    assert!(!transient_node_transport_error_v1("task_poll_http_403"));
    assert!(!transient_node_transport_error_v1(
        "node_update_required_http_426"
    ));
    assert!(!transient_node_transport_error_v1(
        "task_poll_response_invalid"
    ));
}

#[derive(Debug)]
struct NodeServiceInstanceLockV1 {
    _file: std::fs::File,
}

fn node_service_lock_contention_v1(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return true;
    }

    #[cfg(target_os = "windows")]
    {
        // Windows LockFileEx may report lock/share contention as
        // ERROR_SHARING_VIOLATION (32) or ERROR_LOCK_VIOLATION (33)
        // rather than mapping it to ErrorKind::WouldBlock.
        return matches!(error.raw_os_error(), Some(32) | Some(33));
    }

    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}
fn acquire_node_service_instance_lock_at_v1(
    data_dir: &std::path::Path,
) -> Result<NodeServiceInstanceLockV1, String> {
    use fs2::FileExt;

    std::fs::create_dir_all(data_dir)
        .map_err(|_| "node_service_lock_directory_failed".to_string())?;

    let lock_path = data_dir.join("node-service.lock");

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(&lock_path)
        .map_err(|_| "node_service_lock_open_failed".to_string())?;

    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(NodeServiceInstanceLockV1 { _file: file }),
        Err(error) if node_service_lock_contention_v1(&error) => {
            Err("node_service_already_running".to_string())
        }
        Err(_) => Err("node_service_lock_failed".to_string()),
    }
}

fn acquire_node_service_instance_lock_v1() -> Result<NodeServiceInstanceLockV1, String> {
    acquire_node_service_instance_lock_at_v1(&crate::adapters::app_data_dir())
}

#[cfg(test)]
#[test]
fn node_service_instance_lock_v1_rejects_second_holder() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);

    let dir = std::env::temp_dir().join(format!(
        "edgeswarm-node-lock-test-{}-{}",
        std::process::id(),
        nonce
    ));

    let first = acquire_node_service_instance_lock_at_v1(&dir).expect("first lock should succeed");

    let second = acquire_node_service_instance_lock_at_v1(&dir);

    assert_eq!(
        second.err().as_deref(),
        Some("node_service_already_running")
    );

    drop(first);

    let third = acquire_node_service_instance_lock_at_v1(&dir);

    assert!(third.is_ok(), "lock should release when first holder exits");

    drop(third);
    let _ = std::fs::remove_dir_all(&dir);
}

fn model_disk_free_gb_v1() -> u64 {
    let root = crate::core::model_provisioning::model_root_v1();
    let disks = Disks::new_with_refreshed_list();

    let matched = disks
        .list()
        .iter()
        .filter(|disk| root.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().components().count());

    matched
        .map(|disk| disk.available_space() / 1024 / 1024 / 1024)
        .or_else(|| {
            disks
                .list()
                .iter()
                .map(|disk| disk.available_space() / 1024 / 1024 / 1024)
                .max()
        })
        .unwrap_or(0)
}

// LINUX_V174_RUNTIME_BUILD_REPORTING
// Report the actual packaged llama-server version, not a build
// number inferred from the Swarm application version.
#[cfg(target_os = "linux")]
fn linux_llama_runtime_build_v174() -> u64 {
    let Ok(runtime) = resolve_llama_server_path_v1() else {
        return 0;
    };
    let Ok(output) = std::process::Command::new(runtime)
        .arg("--version")
        .output()
    else {
        return 0;
    };
    if !output.status.success() {
        return 0;
    }
    let version = format!(
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    version
        .split("build ")
        .nth(1)
        .and_then(|tail| tail.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|number| number.parse::<u64>().ok())
        .unwrap_or(0)
}

fn model_recommendation_payload_v1(state: &NodeState) -> Value {
    let mut device=unbudgeted_payload192(state);
    device["storage192"]=crate::core::model_provisioning::storage192::report().unwrap_or(Value::Null);
    device
}
fn unbudgeted_payload192(state:&NodeState)->Value {
    let ram_gb = state.hardware.total_memory_bytes as f64 / 1024.0 / 1024.0 / 1024.0;
    let backend = state.acceleration.backend.to_ascii_lowercase();
    let macos = state.platform.os.eq_ignore_ascii_case("macos");

    let payload=json!({
        "nodeType": "laptop-node",
        "platform": state.platform.os,
        "architecture": state.platform.architecture,
        "ramGb": ram_gb,
        "diskFreeGb": model_disk_free_gb_v1(),
        "cpuCores": state.hardware.logical_cpu_count,
        "gpuVendor": if macos { "Apple" } else { "" },
        "gpuName": state.acceleration.device_name.clone()
            .unwrap_or_else(|| state.hardware.cpu_brand.clone()),
        "cudaAvailable": backend.contains("cuda"),
        "metalAvailable":
            state.acceleration.available && backend == "metal",
        "gpuMemoryMb":
            state
                .acceleration
                .vram_bytes
                .map(|bytes| {
                    bytes / 1024 / 1024
                }),
        "appVersion": env!("CARGO_PKG_VERSION"),
        "hardwareId":state.hardware_identity.hardware_id,
        "supportsSignedEngineProfilesV190":
            cfg!(all(target_os="linux",target_arch="x86_64"))
            &&crate::core::controlled_execution_v1::enabled(),
        "supportsPreferredModelRegistryV20261102":
            true,
        "llamaRuntimeBuild":
            if cfg!(target_os = "windows") {
                12102
            } else {
                #[cfg(target_os = "linux")]
                {
                    linux_llama_runtime_build_v174()
                }
                #[cfg(not(target_os = "linux"))]
                {
                    0
                }
            }
    });
    #[cfg(windows)]
    {
        let mut payload=payload;
        if let Some(hint)=crate::runtime::windows_giz_v190::detect().and_then(|c|c.hint()){
            println!("WINDOWS_GIZ_CANDIDATE={}",hint["quantization"]);
            payload["windowsGizInferCandidateV190"]=hint;
            payload["supportsSignedEngineProfilesV190"]=json!(
                crate::core::controlled_execution_v1::enabled());
        }
        payload
    }
    #[cfg(not(windows))]
    {payload}
}

fn sync_recommended_model_pack_v171(
    state: &NodeState,
    stop: &Arc<AtomicBool>,
) -> Result<bool, String> {
    let payload =
        model_recommendation_payload_v1(
            state,
        );

    let base_url =
        env::var("GCP_BASE_URL")
            .unwrap_or_else(|_| {
                DEFAULT_BACKEND_URL
                    .to_string()
            });

    println!(
        "MODEL_PACK_SYNC_VERSION=v1.7.2"
    );

    println!(
        "MODEL_RECOMMENDATION_REQUESTED=true"
    );

    let recommendation =
        fetch_model_recommendation_v1(
            &base_url,
            &payload,
        )?;

    println!(
        "MODEL_RECOMMENDATION={}",
        recommendation.model_id
    );

    if recommendation.download_blocked {
        println!(
            "MODEL_PACK_SYNC_BLOCKED=true"
        );

        println!(
            "MODEL_PROVISIONING_REQUIRED=false"
        );

        return Ok(false);
    }

    if matches!(recommendation.runtime.as_str(),"zinc"|"gizinfer"){
        #[cfg(target_os="linux")]
        {
            if !controlled_local_running_v1(stop){
                return Ok(false);
            }
            if recommendation.should_download{
                let registry=crate::core::signed_model_registry::
                    fetch_signed_model_registry_v171()?;
                crate::core::model_provisioning::stage_engine_pack_v190(
                    &recommendation,&registry,stop.clone())?;
                println!("SIGNED_ENGINE_PACKAGE_STAGED=true");
            }
        }
        // Staging is not capacity certification or paid execution approval.
        return Ok(false);
    }

    if recommendation.files.is_empty() {
        println!(
            "MODEL_PACK_SYNC_REQUIRED=false"
        );

        println!(
            "MODEL_PROVISIONING_REQUIRED=false"
        );

        return Ok(false);
    }

    let model_root =
        crate::core::model_provisioning::
            model_root_v1();

    let mut pending =
        recommendation.clone();

    pending.files =
        recommendation
            .files
            .iter()
            .filter(|artifact| {
                #[cfg(target_os = "macos")]
                if crate::core::macos_model_retirement_v177::skip_retired_download(state, artifact) {
                    println!("MODEL_RETIRED_DOWNLOAD_SKIPPED={}", artifact.filename);
                    return false;
                }
                #[cfg(target_os = "windows")]
                if crate::core::windows_model_retirement_v177::skip_retired_download(state, artifact) {
                    println!("MODEL_RETIRED_DOWNLOAD_SKIPPED={}", artifact.filename);
                    return false;
                }
                if artifact.artifact_role
                    == "vision_projector"
                {
                    return
                        !crate::core::
                            model_provisioning::
                            verify_model_artifact_v1(
                                &model_root,
                                artifact,
                            );
                }

                let Some(model_id) =
                    artifact.model_id.as_deref()
                else {
                    return true;
                };

                !state.models.iter().any(
                    |model| {
                        model.selected_model
                            == model_id
                            && model.status
                                == "ready"
                    },
                )
            })
            .cloned()
            .collect();

    println!(
        "MODEL_PACK_ARTIFACT_COUNT={}",
        recommendation.files.len()
    );

    println!(
        "MODEL_PACK_PENDING_ARTIFACT_COUNT={}",
        pending.files.len()
    );

    if pending.files.is_empty() {
        println!(
            "MODEL_PACK_SYNC_REQUIRED=false"
        );

        println!(
            "MODEL_PROVISIONING_REQUIRED=false"
        );

        return Ok(false);
    }

    println!(
        "MODEL_PACK_SYNC_REQUIRED=true"
    );

    println!(
        "MODEL_PROVISIONING_STARTED=true"
    );

    let signed_registry =
        crate::core::signed_model_registry::fetch_signed_model_registry_v171()?;

    crate::core::model_provisioning::bind_signed_recommendation_v1(
        &mut pending,
        &signed_registry.payload.models,
        state.hardware.total_memory_bytes,
    )?;

    println!("MODEL_PACK_SIGNED_ARTIFACT_BINDING=PASS");

    let paths =
        provision_recommendation_v1(
            &pending,
        )?;

    if paths.len() != pending.files.len() {
        return Err(
            "provisioned_artifact_count_mismatch"
                .into()
        );
    }

    let model_count =
        pending
            .files
            .iter()
            .filter(|artifact| {
                artifact.artifact_role
                    == "model"
            })
            .count();

    let projector_count =
        pending
            .files
            .iter()
            .filter(|artifact| {
                artifact.artifact_role
                    == "vision_projector"
            })
            .count();

    println!(
        "MODEL_PACK_MODEL_ARTIFACTS={model_count}"
    );

    println!(
        "MODEL_PACK_PROJECTOR_ARTIFACTS={projector_count}"
    );

    println!(
        "MODEL_PROVISIONING_COMPLETE=true"
    );

    // The existing automatic certification
    // pass below remains the only authority
    // that promotes a model to ready/certified.
    println!(
        "MODEL_PACK_CERTIFICATION_DEFERRED_TO_EXISTING_AUTO_CERT=true"
    );

    Ok(true)
}


struct TaskWorkerOutcomeV1 {
    correction_requested: bool,
}

fn run_claimed_task_worker_v1(
    task: TaskEnvelope,
    llama: Option<ProductionLlamaClient>,
    mut auth: crate::core::production_task_http::LocalAuth,
    wallet_address: String,
    hardware: String,
    private_key: Zeroizing<String>,
    active_selected_model: Option<String>,
    active_capability: Option<String>,
    active_runtime: Option<String>,
    runtime_acceleration: String,
    poll_capabilities: Vec<String>,
    active_company_runtime_v1:
        Option<crate::core::company_model::CompanyModelRuntimeKeyV1>,
    stop: Arc<AtomicBool>,
) -> Result<TaskWorkerOutcomeV1, String> {
    if crate::core::controlled_execution_v1::enabled()
        && (task.node_control_v1.is_none()
            ||!controlled_local_running_v1(stop.as_ref())){
        return Err("controlled_worker_assignment_not_admitted".into());
    }
    if task.node_control_v1.is_some(){
        use crate::core::{controlled_execution_v1,controlled_attempt_transport_v1::AttemptTransport};
        if !controlled_execution_v1::enabled(){
            return Err("controlled_native_execution_activation_locked".into());
        }
        if active_company_runtime_v1.is_some()||llama.is_none()
            ||task.selected_model.as_deref()!=active_selected_model.as_deref()
            ||task.required_model.as_deref()!=active_capability.as_deref(){
            return Err("controlled_native_runtime_identity_mismatch".into());
        }
        let origin=crate::core::production_task_http::api_base();
        if origin!="https://api.edgeswarm.io"{
            return Err("controlled_event_origin_not_approved".into());
        }
        // Release must explicitly provision the independently approved
        // existing control signer. Never trust a task-supplied key.
        let signer=controlled_execution_v1::approved_control_signer()
            .ok_or("controlled_cancel_signer_not_configured")?;
        let transport=AttemptTransport::approved_https("https://api.edgeswarm.io/","api.edgeswarm.io")?
            .with_cancel_signer(signer)?;
        let root=crate::adapters::app_data_dir().join("controlled-attempt-journal-v1");
        controlled_execution_v1::run_with_context_v190(task.clone(),&hardware,private_key.as_str(),auth,&transport,
            &root,stop.as_ref(),Duration::from_secs(5),
            |stale|{
                let client=SupabaseAuthClient::from_env()?;
                crate::core::production_task_http::refresh_auth(&client,&stale.access_token)
            },
            |assignment,execution_id,task_auth,callback,fence|{
                // CONTROLLED_GIZINFER_RETRIEVAL_V190: the planner and search
                // use the exact execution ID acknowledged by the server.
                let mut execution=task.clone();
                let started=Instant::now();
                let ceiling=task.execution_contract.as_ref().and_then(|c|c.absolute_ceiling_ms).ok_or("controlled_deadline_missing")?;
                let remaining=||ceiling.checked_sub(started.elapsed().as_millis() as u64)
                    .filter(|n|*n>0).ok_or_else(||"controlled_retrieval_deadline".to_string());
                let check=||->Result<(),String>{
                    if fence.load(Ordering::Acquire)||stop.load(Ordering::Acquire){return Err("controlled_execution_fenced".into());}
                    remaining()?;Ok(())
                };
                let mut prepared=None;
                if task.tool_contract.is_some(){
                    use crate::core::web_retrieval_tool_v1::{RetrievalHooksV190,prepare_node_web_retrieval_shared_v190};
                    let client=llama.as_ref().ok_or("controlled_retrieval_runtime_missing")?;
                    let ctx=client.gizinfer_context_v190().ok_or("controlled_retrieval_runtime_mismatch")?;
                    let natural=task.execution_contract.as_ref().and_then(|c|c.context_derived_output_v190)==Some(true);
                    let reserve=if natural{1}else{u32::try_from(task.max_output_tokens.ok_or("retrieval_budget_missing")?).map_err(|_|"retrieval_budget_invalid")?};
                    let cap=ctx.checked_sub(reserve).filter(|n|*n>0).ok_or("retrieval_input_capacity_missing")? as usize;
                    let mut plan=|p:&str|client.execute_gizinfer_web_planner_v190(p,remaining()?,fence);
                    let mut search=|q:&str,l:u64,n:u64|transport.search_v190(assignment,execution_id,private_key.as_str(),task_auth,q,l,n,fence);
                    let count=|p:&str|client.gizinfer_evidence_count_v190(p,&task.prompt,remaining().ok()?,fence);
                    let mut hooks=RetrievalHooksV190{plan:&mut plan,search:&mut search,count:&count,check:&check,input_capacity_v190:Some(cap)};
                    let result=prepare_node_web_retrieval_shared_v190(&task,&mut hooks,None)?.ok_or("controlled_retrieval_not_runnable")?;
                    if result.source_count==0{return Err("controlled_retrieval_no_evidence".into());}
                    execution.prompt=result.prompt.clone();prepared=Some(result);
                }
                check()?;
                if let Some(c)=execution.execution_contract.as_mut(){c.absolute_ceiling_ms=Some(remaining()?);}
                let mut result=build_task_submit_payload(
                    &execution,&task.prompt,llama.as_ref(),None,&task_auth.provider_email,
                    &wallet_address,&hardware,private_key.as_str(),active_selected_model.as_deref(),
                    active_capability.as_deref(),active_runtime.as_deref(),&runtime_acceleration,
                    true,Some(callback),task_auth,execution_id,&stop,None,None,Some(fence))?;
                check()?;
                if let Some(p)=prepared{
                    let hash=crate::core::node_control_wire_v1::digest(p.ledger_json.as_bytes());
                    let signature=result_signing::sign_tool_execution(&task.task_id_text(),&hash,&hardware,private_key.as_str())?;
                    let obj=result.get_mut("payload").and_then(Value::as_object_mut).ok_or("controlled_retrieval_result_invalid")?;
                    obj.insert("toolExecutionJson".into(),Value::String(p.ledger_json));
                    obj.insert("toolExecutionHash".into(),Value::String(hash));
                    obj.insert("toolExecutionSignature".into(),Value::String(signature));
                    obj.insert("retrievalTelemetryV176".into(),p.telemetry_v176);
                    println!("CONTROLLED_RETRIEVAL_LEDGER_SIGNED=true searches={} sources={}",p.search_count,p.source_count);
                }
                Ok(result)
            }
        )?;
        println!("CONTROLLED_RESULT_RECEIVED_FOR_VERIFICATION=true");
        return Ok(TaskWorkerOutcomeV1{correction_requested:false});
    }
    // HIVE_COMPANY_MODEL_WORKER_AFFINITY_V1
    // Neither normal nor company tasks may cross runtime modes.
    match (&task.company_model, &active_company_runtime_v1) {
        (None, None) => {}
        (Some(contract_v1), Some(active_v1)) => {
            if !crate::core::company_model_http::
                company_model_node_enabled_v1()
                || contract_v1.contract_version
                    != crate::core::company_model::
                        COMPANY_MODEL_EXECUTION_CONTRACT_V1
                || !contract_v1.company_model_id.eq_ignore_ascii_case(
                    &active_v1.company_model_id
                )
                || contract_v1.company_model_version != active_v1.version
                || !contract_v1.base_model_id.eq_ignore_ascii_case(
                    &active_v1.base_model_id
                )
                || !contract_v1.adapter_sha256.eq_ignore_ascii_case(
                    &active_v1.adapter_sha256
                )
                || active_selected_model.as_deref()
                    .map(|model_v1| model_v1.eq_ignore_ascii_case(
                        &active_v1.base_model_id
                    )) != Some(true)
            {
                return Err("hive_task_adapter_affinity_mismatch".into());
            }

            let actual_sha_v1 = crate::core::lora_training::
                sha256_file_v1(&active_v1.adapter_path)?;
            if !actual_sha_v1.eq_ignore_ascii_case(
                &active_v1.adapter_sha256
            ) {
                return Err("hive_task_adapter_hash_mismatch".into());
            }
        }
        _ => return Err("hive_task_runtime_mode_mismatch".into()),
    }

    let auth_client = SupabaseAuthClient::from_env()?;

    let http = Client::builder()
        .timeout(Duration::from_secs(65))
        .build()
        .map_err(|_| "backend_http_client_failed".to_string())?;

    let task_id = task.task_id_text();

let provider_email_for_task_v1 =
    auth.provider_email.clone();

let adaptive_internal_streaming_v1 =
    task_adaptive_neural_execution_v1(
        &task
    );

let adaptive_progress_requested_v1 =
    task.dynamic_funding_v176.is_none() &&
    task_adaptive_progress_reporting_v1(
        &task
    );

let execution_started_v1 =
    Instant::now();

let execution_id_v1 =
    format!(
        "{}-{}",
        task_id,
        std::time::SystemTime::now()
            .duration_since(
                std::time::UNIX_EPOCH
            )
            .unwrap_or_default()
            .as_nanos()
    );

// ADAPTIVE_EXECUTION_PROGRESS_WORKER_V1
let mut progress_enabled_v1 = false;
let mut progress_sequence_v1 = 0_u64;
let mut progress_output_chars_v1 = 0_u64;
let mut progress_last_reported_chars_v1 = 0_u64;
let mut progress_first_chunk_sent_v1 = false;

let mut progress_last_report_v1 =
    Instant::now();

let mut progress_sender_v1 = None;
let mut progress_worker_v1 = None;

if adaptive_progress_requested_v1 {
    let (sender_v1, receiver_v1) =
        mpsc::channel::<(
            String,
            String,
            u64,
            u64,
            u64
        )>();

    let task_for_progress_v1 =
        task.task_id.clone();

    let provider_for_progress_v1 =
        provider_email_for_task_v1.clone();

    let hardware_for_progress_v1 =
        hardware.clone();

    let mut progress_auth_v1 =
        auth.clone();

    let progress_http_v1 =
        Client::builder()
            .timeout(
                Duration::from_secs(15)
            )
            .build()
            .map_err(|_| {
                "progress_http_client_build_failed"
                    .to_string()
            })?;

    let worker_v1 =
        thread::spawn(move || {
            let progress_auth_client_v1 =
                match SupabaseAuthClient::from_env() {
                    Ok(client) => client,

                    Err(error) => {
                        println!(
                            "PROGRESS_WORKER_AUTH_FAILED={error}"
                        );

                        return;
                    }
                };

            // SWARM_EXECUTION_LIVENESS_V1
            let mut last: Option<(String,u64,u64)> = None;
            loop {
                let (execution_id_for_event_v1,event_v1,output_chars_v1) =
                    match receiver_v1.recv_timeout(Duration::from_secs(20)) {
                        Ok((id,event,_,chars,_)) => (id,event,chars),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let Some((id,_,chars)) = last.as_ref() else { continue; };
                            (id.clone(),"generation.progress".into(),*chars)
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                let sequence_v1 = last.as_ref().map_or(1,|(_,seq,_)|seq+1);
                let elapsed_ms_v1 = execution_started_v1.elapsed().as_millis() as u64;
                match send_task_progress_with_retry(
                    &progress_http_v1,
                    &progress_auth_client_v1,
                    &mut progress_auth_v1,
                    &task_for_progress_v1,
                    &provider_for_progress_v1,
                    &hardware_for_progress_v1,
                    &execution_id_for_event_v1,
                    &event_v1,
                    sequence_v1,
                    output_chars_v1,
                    elapsed_ms_v1,
                ) {
                    Ok(status) => {
                        last = Some((execution_id_for_event_v1.clone(),sequence_v1,output_chars_v1));
                        println!(
                            "TASK_PROGRESS_HTTP_STATUS={} EVENT={} SEQUENCE={}",
                            status,
                            event_v1,
                            sequence_v1
                        );
                    }

                    Err(error) => {
                        println!(
                            "TASK_PROGRESS_WORKER_FAILED={error}"
                        );

                        println!(
                            "PROGRESS_TELEMETRY_NON_FATAL=true"
                        );

                        break;
                    }
                }
            }

            println!(
                "TASK_PROGRESS_WORKER_STOPPED=true"
            );
        });

    progress_sender_v1 =
        Some(sender_v1);

    progress_worker_v1 =
        Some(worker_v1);

    progress_sequence_v1 = 1;

    let queued_v1 =
        progress_sender_v1
            .as_ref()
            .map(|sender| {
                sender.send((
                    execution_id_v1.clone(),
                    "generation.started".into(),
                    1,
                    0,
                    0,
                ))
                .is_ok()
            })
            .unwrap_or(false);

    progress_enabled_v1 =
        queued_v1;

    println!(
        "ADAPTIVE_PROGRESS_START_QUEUED={queued_v1}"
    );
}

let stream_requested_v1 =
    task_realtime_neural_streaming_v1(
        &task
    );

let mut stream_enabled_v1 = false;
let mut stream_sequence_v1 = 0_u64;
let mut stream_buffer_v1 = String::new();
let mut stream_last_flush_v1 = Instant::now();

// ASYNC_NODE_STREAM_SENDER_V1
//
// The llama.cpp SSE reader only queues frames.
// A dedicated worker performs authenticated HTTP delivery so
// network latency cannot stall local token generation.
let mut stream_sender_v1 = None;
let mut stream_worker_v1 = None;

if stream_requested_v1 {
    let (sender_v1, receiver_v1) = mpsc::channel::<(String, u64, Value)>();

    let task_id_for_stream_v1 = task.task_id.clone();

    let provider_for_stream_v1 = provider_email_for_task_v1.clone();

    let hardware_for_stream_v1 = hardware.clone();

    let mut stream_auth_v1 = auth.clone();

    let stream_http_v1 = Client::builder()
        // NODE_STREAM_FRAME_TIMEOUT_V2
        // Stream delivery runs on its own worker and must tolerate
        // private Realtime subscription/auth setup on the first frame.
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "stream_http_client_build_failed".to_string())?;

    let worker_v1 = thread::spawn(move || {
        let stream_auth_client_v1 = match SupabaseAuthClient::from_env() {
            Ok(client) => client,

            Err(error) => {
                println!("STREAM_WORKER_AUTH_CLIENT_FAILED={error}");
                return;
            }
        };

        for (event_v1, sequence_v1, payload_v1) in receiver_v1 {
            match send_stream_frame_with_retry(
                &stream_http_v1,
                &stream_auth_client_v1,
                &mut stream_auth_v1,
                &task_id_for_stream_v1,
                &provider_for_stream_v1,
                &hardware_for_stream_v1,
                &event_v1,
                sequence_v1,
                payload_v1,
            ) {
                Ok(status) => {
                    println!(
                        "STREAM_FRAME_HTTP_STATUS={} EVENT={} SEQUENCE={}",
                        status, event_v1, sequence_v1
                    );
                }

                Err(error) => {
                    println!(
                        "STREAM_WORKER_FAILED={} EVENT={} SEQUENCE={}",
                        error, event_v1, sequence_v1
                    );
                    println!("STREAMING_NON_FATAL=true");
                    break;
                }
            }
        }

        println!("STREAM_WORKER_STOPPED=true");
    });

    stream_sender_v1 = Some(sender_v1);

    stream_worker_v1 = Some(worker_v1);

    stream_sequence_v1 = 1;

    let queued_v1 = stream_sender_v1
        .as_ref()
        .map(|sender| {
            sender
                .send((
                    "generation.started".into(),
                    stream_sequence_v1,
                    json!({
                        "modelIdUsed":
                            active_selected_model,
                        "requiredModel":
                            task.required_model
                    }),
                ))
                .is_ok()
        })
        .unwrap_or(false);

    if queued_v1 {
        stream_enabled_v1 = true;

        println!("STREAM_GENERATION_STARTED_QUEUED=true");
    } else {
        println!("STREAM_GENERATION_STARTED_QUEUED=false");
    }
}

let use_streaming_execution_v1 =
    stream_enabled_v1 ||
    adaptive_internal_streaming_v1;

let use_streaming_execution_v1 =
    use_streaming_execution_v1
        && !crate::core::execution_model::
            task_requires_vision_v171(
                &task
            );

if crate::core::execution_model::
    task_requires_vision_v171(
        &task
    )
{
    println!(
        "VISION_TOKEN_STREAMING_ENABLED=false"
    );
}


println!(
    "INTERNAL_STREAMING_EXECUTION={}",
    use_streaming_execution_v1
);

let mut stream_callback_v1 =
    |delta: &str| {
        // ADAPTIVE_EXECUTION_PROGRESS_CALLBACK_V1
        if adaptive_internal_streaming_v1 {
            progress_output_chars_v1 +=
                delta.chars().count() as u64;

            let should_report_v1 =
                progress_enabled_v1 &&
                (
                    !progress_first_chunk_sent_v1 ||
                    progress_last_report_v1.elapsed()
                        >= Duration::from_secs(5)
                );

            if should_report_v1 {
                progress_sequence_v1 += 1;

                let elapsed_ms_v1 =
                    execution_started_v1
                        .elapsed()
                        .as_millis()
                        as u64;

                let queued_v1 =
                    progress_sender_v1
                        .as_ref()
                        .map(|sender| {
                            sender.send((
                                execution_id_v1.clone(),
                                "generation.progress".into(),
                                progress_sequence_v1,
                                progress_output_chars_v1,
                                elapsed_ms_v1,
                            ))
                            .is_ok()
                        })
                        .unwrap_or(false);

                if queued_v1 {
                    progress_first_chunk_sent_v1 =
                        true;

                    progress_last_report_v1 =
                        Instant::now();

                    progress_last_reported_chars_v1 =
                        progress_output_chars_v1;
                } else {
                    progress_enabled_v1 =
                        false;

                    println!(
                        "TASK_PROGRESS_QUEUE_FAILED=true"
                    );
                }
            }
        }

        // Customer-visible chunks remain realtime-only.
        if !stream_enabled_v1 {
            return;
        }

        stream_buffer_v1.push_str(delta);

    let should_flush_v1 = stream_buffer_v1.chars().count() >= 96
        || stream_last_flush_v1.elapsed() >= Duration::from_millis(250)
        || delta.contains('\n');

    if !should_flush_v1 {
        return;
    }

    let text_v1 = std::mem::take(&mut stream_buffer_v1);

    stream_sequence_v1 += 1;

    let queued_v1 = stream_sender_v1
        .as_ref()
        .map(|sender| {
            sender
                .send((
                    "chunk".into(),
                    stream_sequence_v1,
                    json!({
                        "text": text_v1
                    }),
                ))
                .is_ok()
        })
        .unwrap_or(false);

    if queued_v1 {
        stream_last_flush_v1 = Instant::now();
    } else {
        println!("STREAM_CHUNK_QUEUE_FAILED=true");

        stream_enabled_v1 = false;
        stream_buffer_v1.clear();
    }
};

// NODE_NATIVE_WEB_RETRIEVAL_V1
//
// A stage=required tool contract means the backend has already
// performed search #1 and delivered ticketed URLs with the task.
// This node fetches/parses those URLs locally, reasons over the
// evidence, and uses the broker only for search #2+.
let mut execution_task_v1 =
    task.clone();

let mut accepted_answer_v1: Option<ProductionInferenceResult> = None;
let mut retrieval_telemetry_v176: Option<Value> = None;
let mut tool_execution_json_v1:
    Option<String> = None;

let mut node_web_retrieval_error_v1:
    Option<String> = None;

let node_web_retrieval_required_v1 =
    task.tool_contract
        .as_ref()
        .and_then(|contract| {
            contract.stage.as_deref()
        })
        .map(|stage| {
            stage.eq_ignore_ascii_case(
                "required"
            )
        })
        .unwrap_or(false);

// FUNDED_RETRIEVAL_LEASE_V176
let retrieval_funding_v176 =
    if node_web_retrieval_required_v1 && task.dynamic_funding_v176.is_some() {
        (|| {
            let client = llama.as_ref().ok_or("neural_runtime_unavailable")?;
            crate::core::dynamic_funding_v176::FundingSessionV176::start(
                &task, client.funding_base_url_v176(), &auth, &hardware,
                &execution_id_v1, &stop,
                task.execution_contract.as_ref().and_then(|c| c.absolute_ceiling_ms),
            ).map(Some)
        })()
    } else { Ok(None) };

if let Err(reason) = &retrieval_funding_v176 {
    println!("FUNDED_RETRIEVAL_START=FAIL");
    node_web_retrieval_error_v1 = Some(reason.clone());
}

if node_web_retrieval_required_v1 && node_web_retrieval_error_v1.is_none() {
    match llama.as_ref() {
        Some(llama_client_v1) => {
            let enabled = buffered_answer_first_eligible_v1(
                &task, active_selected_model.as_deref(),
                active_capability.as_deref());

            let mut candidate_runner = |prompt: &str| {
                if stop.load(Ordering::Acquire) {
                    return Err("node_stopping".into());
                }

                let ceiling = task.execution_contract.as_ref()
                    .and_then(|c| c.absolute_ceiling_ms)
                    .unwrap_or(900000).min(900000);

                let remaining = ceiling.checked_sub(
                    execution_started_v1.elapsed().as_millis() as u64
                ).filter(|n| *n > 0)
                    .ok_or("node_owned_execution_deadline")?;

                let mut buffer_only = |_: &str| {};

                llama_client_v1.execute_customer_v176(
                    prompt, &task.prompt,
                    effective_output_budget_v176(&task,true),
                    true, Some(remaining), None,
                    Some(&mut buffer_only), None
                )
            };

            match prepare_node_web_retrieval_v1(
                &task,
                llama_client_v1,
                &auth.access_token,
                &provider_email_for_task_v1,
                &hardware,
                if enabled { Some(&mut candidate_runner) } else { None },
            ) {
                Ok(Some(prepared_v1)) => {
                    println!(
                        "NODE_WEB_RETRIEVAL_V1=PASS searches={} sources={} ms={}",
                        prepared_v1.search_count,
                        prepared_v1.source_count,
                        prepared_v1.elapsed_ms
                    );

                    println!("RETRIEVAL_TELEMETRY_V176={}", prepared_v1.telemetry_v176);
                    accepted_answer_v1 = prepared_v1.accepted_answer_v1;
                    retrieval_telemetry_v176 = Some(prepared_v1.telemetry_v176);
                    execution_task_v1.prompt =
                        prepared_v1.prompt;

                    tool_execution_json_v1 =
                        Some(
                            prepared_v1.ledger_json
                        );
                }

                Ok(None) => {
                    node_web_retrieval_error_v1 =
                        Some(
                            "node_web_retrieval_required_contract_not_runnable"
                                .into()
                        );
                }

                Err(error) => {
                    println!(
                        "NODE_WEB_RETRIEVAL_V1=FAIL error={}",
                        error
                    );

                    node_web_retrieval_error_v1 =
                        Some(error);
                }
            }
        }

        None => {
            node_web_retrieval_error_v1 =
                Some(
                    "node_web_retrieval_neural_runtime_unavailable"
                        .into()
                );
        }
    }
}

let mut selected_context_error_v1 = false;

if let Some(packet_v1) = task.selected_context_v1.as_ref() {
    let task_id_v1 = task.task_id_text();
    let enabled_v1 =
        std::env::var("SWARM_SELECTED_CONTEXT_CANARY_V1")
            .ok().as_deref() == Some("1")
        && std::env::var("SWARM_SELECTED_CONTEXT_TASK_ID_V1")
            .ok().as_deref() == Some(task_id_v1.as_str());

    match crate::core::swarm_selected_context_v1::prepare_inference_prompt_v1(
        &execution_task_v1.prompt,
        Some(&packet_v1.to_string()),
        &task_id_v1,
        enabled_v1,
        node_web_retrieval_required_v1,
    ) {
        Ok(prompt_v1) => {
            execution_task_v1.prompt = prompt_v1;
            println!("SELECTED_CONTEXT_HANDOFF_V1=ACCEPTED");
        }
        Err(reason_v1) => {
            selected_context_error_v1 = true;
            println!("SELECTED_CONTEXT_HANDOFF_V1=REJECTED reason={reason_v1}");
        }
    }
}
// SWARM_VISION_WORKER_FETCH_EXECUTION_V1
let mut vision_asset_error_v1:
    Option<String> = None;

let prepared_vision_assets_v1 =
    if crate::core::execution_model::
        task_requires_vision_v171(
            &task
        )
    {
        let fetch_result_v1 =
            (|| ->
                Result<
                    PreparedVisionAssetsV1,
                    String
                >
            {
                let vision_auth_client_v1 =
                    SupabaseAuthClient::from_env()?;

                prepare_vision_assets_v1(
                    &task,
                    &vision_auth_client_v1,
                    &mut auth,
                    &hardware,
                )?
                .ok_or_else(|| {
                    "vision_assets_missing_after_admission"
                        .to_string()
                })
            })();

        match fetch_result_v1 {
            Ok(prepared_v1) => {
                println!(
                    "VISION_ASSET_PREPARE=PASS"
                );

                println!(
                    "VISION_ASSET_PREPARED_COUNT={}",
                    prepared_v1.assets.len()
                );

                Some(prepared_v1)
            }

            Err(error_v1) => {
                println!(
                    "VISION_ASSET_PREPARE=FAIL error={}",
                    error_v1
                );

                vision_asset_error_v1 =
                    Some(error_v1);

                None
            }
        }
    } else {
        None
    };

let buffered_answer_reused_v1 = accepted_answer_v1.is_some();

let mut submit_payload =
    if node_web_retrieval_error_v1.is_some()
        || selected_context_error_v1
        || vision_asset_error_v1.is_some()
    {
        failure_payload(
            &task,
            &provider_email_for_task_v1,
            &wallet_address,
            &hardware,
            private_key.as_str(),
            if selected_context_error_v1 {
                "selected_context_invalid"
            } else if node_web_retrieval_error_v1.is_some() {
                "node_web_retrieval_failed"
            } else {
                "vision_asset_fetch_failed"
            },
        )?
    } else {
        build_task_submit_payload(
            &execution_task_v1,
            &task.prompt,
            llama.as_ref(),
            prepared_vision_assets_v1.as_ref(),
            &provider_email_for_task_v1,
            &wallet_address,
            &hardware,
            private_key.as_str(),
            active_selected_model.as_deref(),
            active_capability.as_deref(),
            active_runtime.as_deref(),
            &runtime_acceleration,
            use_streaming_execution_v1,
            if use_streaming_execution_v1 {
                Some(
                    &mut stream_callback_v1
                        as &mut dyn FnMut(&str)
                )
            } else {
                None
            },
            &auth, &execution_id_v1, &stop,
            retrieval_funding_v176.as_ref().ok().and_then(|s| s.as_ref()),
            accepted_answer_v1.take(),None,
        )?
    };

drop(retrieval_funding_v176);

if let Some(tool_execution_json_v1) =
    tool_execution_json_v1
{
    let tool_execution_hash_v1 =
        Sha256::digest(
            tool_execution_json_v1.as_bytes()
        )
        .iter()
        .map(|byte| {
            format!("{byte:02x}")
        })
        .collect::<String>();

    let tool_execution_signature_v1 =
        result_signing::sign_tool_execution(
            &task.task_id_text(),
            &tool_execution_hash_v1,
            &hardware,
            private_key.as_str(),
        )?;

    let payload_object_v1 =
        submit_payload
            .get_mut("payload")
            .and_then(
                Value::as_object_mut
            )
            .ok_or_else(|| {
                "tool_execution_payload_object_missing"
                    .to_string()
            })?;

    if let Some(metrics) = retrieval_telemetry_v176.take() {
        payload_object_v1.insert("retrievalTelemetryV176".into(), metrics);
    }

    payload_object_v1.insert(
        "toolExecutionJson".into(),
        Value::String(
            tool_execution_json_v1
        ),
    );

    payload_object_v1.insert(
        "toolExecutionHash".into(),
        Value::String(
            tool_execution_hash_v1
        ),
    );

    payload_object_v1.insert(
        "toolExecutionSignature".into(),
        Value::String(
            tool_execution_signature_v1
        ),
    );

    println!(
        "NODE_WEB_RETRIEVAL_LEDGER_SIGNED=true"
    );
}

if buffered_answer_reused_v1 &&
    submit_payload.pointer("/payload/status").and_then(Value::as_str)
        == Some("success")
{
    if let Some(raw) = submit_payload.pointer("/payload/aiOutput")
        .and_then(Value::as_str)
    {
        if let Ok(envelope) = serde_json::from_str::<Value>(raw) {
            if let Some(answer) = envelope.get("response").and_then(Value::as_str) {
                stream_callback_v1(answer);
                println!("ACCEPTED_ANSWER_PROGRESS_REPORTED=true");
            }
        }
    }
}

drop(stream_callback_v1);

// ADAPTIVE_EXECUTION_FINAL_PROGRESS_V1
// ADAPTIVE_CORRECTION_FINAL_PROGRESS_V1
// A correction is dispatched through this same worker path,
// so it receives its own executionId and progress sequence.
if (
    progress_enabled_v1 &&
    progress_output_chars_v1 >
        progress_last_reported_chars_v1
) {
    progress_sequence_v1 += 1;

    let elapsed_ms_v1 =
        execution_started_v1
            .elapsed()
            .as_millis()
            as u64;

    let queued_v1 =
        progress_sender_v1
            .as_ref()
            .map(|sender| {
                sender.send((
                    execution_id_v1.clone(),
                    "generation.progress".into(),
                    progress_sequence_v1,
                    progress_output_chars_v1,
                    elapsed_ms_v1,
                ))
                .is_ok()
            })
            .unwrap_or(false);

    println!(
        "ADAPTIVE_FINAL_PROGRESS_QUEUED={queued_v1}"
    );
}

if (
    stream_enabled_v1 &&
    !stream_buffer_v1.is_empty()
) {
    let text_v1 = std::mem::take(&mut stream_buffer_v1);

    stream_sequence_v1 += 1;

    let queued_v1 = stream_sender_v1
        .as_ref()
        .map(|sender| {
            sender
                .send((
                    "chunk".into(),
                    stream_sequence_v1,
                    json!({
                        "text": text_v1
                    }),
                ))
                .is_ok()
        })
        .unwrap_or(false);

    if !queued_v1 {
        println!("STREAM_FINAL_CHUNK_QUEUE_FAILED=true");

        stream_enabled_v1 = false;
    }
}

if stream_enabled_v1 {
    let inference_succeeded_v1 = submit_payload
        .pointer("/payload/status")
        .and_then(Value::as_str)
        == Some("success");

    stream_sequence_v1 += 1;

    let terminal_event_v1 = if inference_succeeded_v1 {
        "generation.completed"
    } else {
        "generation.error"
    };

    let terminal_payload_v1 = if inference_succeeded_v1 {
        let physical_limit_v176 = task.dynamic_funding_v176.is_some() &&
            submit_payload.pointer("/payload/finish_reason").and_then(Value::as_str)==Some("length");
        json!({
            "outputComplete": !physical_limit_v176
        })
    } else {
        json!({
            "code":
                "neural_inference_failed"
        })
    };

    let queued_v1 = stream_sender_v1
        .as_ref()
        .map(|sender| {
            sender
                .send((
                    terminal_event_v1.into(),
                    stream_sequence_v1,
                    terminal_payload_v1,
                ))
                .is_ok()
        })
        .unwrap_or(false);

    if !queued_v1 {
        println!("STREAM_TERMINAL_QUEUE_FAILED=true");
    }
}

// Closing the sender drains the queue and stops the worker.
// Join before submit-result so generation.completed cannot
// arrive after the backend has already emitted verified ready.
drop(stream_sender_v1);

if let Some(worker_v1) =
    stream_worker_v1
{
    if worker_v1.join().is_err() {
        println!(
            "STREAM_WORKER_JOIN_FAILED=true"
        );

        println!(
            "STREAMING_NON_FATAL=true"
        );
    }
}

// ADAPTIVE_PROGRESS_WORKER_FINALIZE_V1
drop(progress_sender_v1);

if let Some(worker_v1) =
    progress_worker_v1
{
    if worker_v1.join().is_err() {
        println!(
            "PROGRESS_WORKER_JOIN_FAILED=true"
        );

        println!(
            "PROGRESS_TELEMETRY_NON_FATAL=true"
        );
    }
}

let outcome =
    submit_with_retry(
        &http,
        &auth_client,
        &mut auth,
        &submit_payload,
        task.swct_result_ready_v170
    )?;

println!("RESULT_SUBMIT_HTTP_STATUS={}", outcome.status);

let correction_requested_v1 =
    outcome.status == 202
        && outcome
            .body
            .get("correctionRequested")
            .and_then(Value::as_bool)
            == Some(true);

println!(
    "CORRECTION_REQUESTED={}",
    correction_requested_v1
);

if correction_requested_v1 {
    println!(
        "CORRECTION_REDELIVERY_DEFERRED_TO_DISPATCHER=true"
    );
}

    Ok(TaskWorkerOutcomeV1 {
        correction_requested: correction_requested_v1,
    })
}


fn run_capacity_test_at_idle_v1(
    state: &mut NodeState,
    active_selected_model: &Option<String>,
    runtime_acceleration: &mut String,
    base_heartbeat: &mut ProductionHeartbeatV1,
    managed_llama: &mut Option<ManagedRuntimeV1>,
    llama: &mut Option<ProductionLlamaClient>,
    operational_limit: &mut u16,
    single_task_mode_v1: bool,
) -> Result<(), String> {
    println!("CAPACITY_TEST_IDLE_BARRIER_REACHED=true");

    if env::var("EDGESWARM_LLAMA_BASE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .is_some()
    {
        crate::core::certification_progress::
            certification_error_v1(
                "capacity_test_external_runtime_unsupported"
            );

        println!(
            "CAPACITY_TEST_REJECTED=external_runtime"
        );

        return Ok(());
    }

    let Some(selected_model_v1) =
        active_selected_model.clone()
    else {
        crate::core::certification_progress::
            certification_error_v1(
                "capacity_test_neural_model_missing"
            );

        println!(
            "CAPACITY_TEST_REJECTED=neural_model_missing"
        );

        return Ok(());
    };

    let model_path_v1 =
        match resolve_active_model_path_v1(
            &selected_model_v1
        ) {
            Ok(path) => path,
            Err(error) => {
                crate::core::certification_progress::
                    certification_error_v1(
                        error.clone()
                    );
                return Ok(());
            }
        };

    let runtime_path_v1 =
        match resolve_llama_server_path_v1() {
            Ok(path) => path,
            Err(error) => {
                crate::core::certification_progress::
                    certification_error_v1(
                        error.clone()
                    );
                return Ok(());
            }
        };

    println!("CAPACITY_TEST_PRODUCTION_RUNTIME_PAUSING=true");

    *llama = None;
    *managed_llama = None;

    thread::sleep(Duration::from_millis(250));

    println!("CAPACITY_TEST_CERTIFICATION_STARTED=true");

    let cert_result_v1 =
        std::panic::catch_unwind(
            std::panic::AssertUnwindSafe(|| {
                certify_model_path_v1(
                    model_path_v1
                        .to_string(),
                    runtime_path_v1
                        .to_string_lossy()
                        .to_string(),
                )
            }),
        );

    println!("CAPACITY_TEST_PRODUCTION_RUNTIME_RESTORING=true");

    *state = NodeState::detect();

    let restart_model_path_v1 =
        resolve_active_model_path_v1(
            &selected_model_v1
        )
        .map_err(|error| {
            format!(
                "capacity_test_runtime_restore_model_failed:{error}"
            )
        })?;

    let config_v1 =
        execution_config_for_certified_model_v1(
            restart_model_path_v1,
            runtime_acceleration.as_str(),
            &selected_model_v1,
        )
        .map_err(|error| {
            format!(
                "capacity_test_runtime_restore_config_failed:{error}"
            )
        })?;

    let runtime_v1 =
        ManagedRuntimeV1::start(Engine::LlamaCpp, &config_v1)
            .map_err(|error| {
                format!(
                    "capacity_test_runtime_restore_start_failed:{error}"
                )
            })?;

    *runtime_acceleration =
        runtime_v1.acceleration().to_string();

    let client_v1 =
        ProductionLlamaClient::new_owned_v190(&runtime_v1)
        .map_err(|error| {
            format!(
                "capacity_test_runtime_restore_client_failed:{error}"
            )
        })?;

    client_v1.health_check()
        .map_err(|error| {
            format!(
                "capacity_test_runtime_restore_health_failed:{error}"
            )
        })?;

    *managed_llama = Some(runtime_v1);
    *llama = Some(client_v1);

    apply_active_model_heartbeat_v1(
        base_heartbeat,
        state,
        &selected_model_v1,
    )?;

    base_heartbeat.runtime_acceleration =
        runtime_acceleration.clone();

    *operational_limit =
        certified_concurrency_for_model_v1(
            state,
            &selected_model_v1,
        );

    if single_task_mode_v1 {
        *operational_limit = 1;
    }

    base_heartbeat.concurrency_limit =
        *operational_limit;

    println!("CAPACITY_TEST_PRODUCTION_RUNTIME_RESTORED=true");
    println!(
        "CAPACITY_TEST_NEW_OPERATIONAL_LIMIT={}",
        operational_limit
    );

    match cert_result_v1 {
        Ok(Ok(())) => {
            println!("CAPACITY_TEST_RESULT=pass");
        }

        Ok(Err(error)) => {
            crate::core::certification_progress::
                certification_error_v1(
                    error.clone()
                );

            println!(
                "CAPACITY_TEST_RESULT=failed_nonfatal|ERROR={error}"
            );
        }

        Err(_) => {
            crate::core::certification_progress::
                certification_error_v1(
                    "capacity_test_panicked"
                );

            println!(
                "CAPACITY_TEST_RESULT=panicked_nonfatal"
            );
        }
    }

    Ok(())
}

// MODEL_MIGRATION_INSTALLED_CERTIFIED_V177
// Only priority changes may reuse existing capacity certificates. New artifact
// identities or changed execution definitions require normal provisioning and
// certification; never reinterpret a running certificate under a new artifact.
fn compatible_registry_refresh_v177(
    previous: &[crate::core::signed_model_registry::SignedModelDefinitionV1],
    fresh: &[crate::core::signed_model_registry::SignedModelDefinitionV1],
    models: &[crate::core::model::ModelState],
) -> bool {
    models.iter().filter(|m| m.status == "ready"
        && m.capacity_status == crate::core::capacity::CapacityStatus::Certified
        && m.certified_concurrency.unwrap_or(0) > 0)
        .all(|m| {
            let Some(old) = previous.iter().find(|d| d.selected_model == m.selected_model) else {
                return false;
            };
            let Some(new) = fresh.iter().find(|d| d.selected_model == m.selected_model) else {
                return false;
            };
            let mut old = old.clone();
            old.priority = new.priority;
            &old == new && new.artifact_id == m.model_id
                && new.capability == m.capability && new.runtime == m.runtime
                && new.tier == m.tier
        })
}

fn compatible_runtime_registry_v190(
    previous:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    fresh:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    models:&[crate::core::model::ModelState],
)->bool{
    let legacy=models.iter().filter(|m|m.runtime=="llama.cpp")
        .cloned().collect::<Vec<_>>();
    compatible_registry_refresh_v177(&previous.payload.models,
        &fresh.payload.models,&legacy)
        &&models.iter().filter(|m|m.runtime!="llama.cpp"
            &&m.status=="ready"
            &&m.capacity_status==crate::core::capacity::CapacityStatus::Certified)
        .all(|m|{
            let old=previous.payload.engine_profiles_v190.iter()
                .find(|p|p.selected_model==m.selected_model&&p.for_this_host());
            let new=fresh.payload.engine_profiles_v190.iter()
                .find(|p|p.selected_model==m.selected_model&&p.for_this_host());
            old==new&&new.is_some_and(|p|
                p.engine==m.runtime&&p.artifact_id==m.model_id
                &&p.capability==m.capability
                &&p.require_production_v190().is_ok())
        })
}

struct IdleModelMigrationV177 {
    target: String,
    target_config: LlamaProcessConfig,
    target_acceleration: String,
    fallback_config: LlamaProcessConfig,
    fallback_acceleration: String,
}

fn monitor_maintenance_job_v1<T:Send>(
    interval:Duration,
    mut running:impl FnMut()->bool,
    mut renew:impl FnMut()->Result<(),String>,
    work:impl FnOnce(Arc<AtomicBool>)->Result<T,String>+Send,
)->Result<T,String>{
    if !running(){return Err("maintenance_local_stop".into());}
    renew()?;
    let cancel=Arc::new(AtomicBool::new(false));
    let result=thread::scope(|scope|{
        let flag=cancel.clone();
        let job=scope.spawn(move||work(flag));
        let mut next=Instant::now()+interval;
        let mut failure=None;
        while !job.is_finished(){
            if !running(){
                failure=Some("maintenance_local_stop".to_string());
            }else if Instant::now()>=next{
                if let Err(error)=renew(){failure=Some(error);}
                next=Instant::now()+interval;
            }
            if failure.is_some(){
                cancel.store(true,Ordering::Release);
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let result=job.join().map_err(|_|"maintenance_worker_panicked".to_string())?;
        if let Some(error)=failure{return Err(error);}
        result
    })?;
    if !running(){return Err("maintenance_local_stop".into());}
    renew()?;
    Ok(result)
}

struct ControlledModelMaintenanceV1<'a>{
    client:&'a crate::core::node_control_client_v1::ControlClient,
    store:&'a crate::core::node_control_client_v1::ControlStore,
    auth_client:&'a SupabaseAuthClient,
    auth:&'a mut crate::core::production_task_http::LocalAuth,
    wallet:&'a str,
    key:&'a str,
    stop:&'a AtomicBool,
    expected:crate::core::node_control_v1::Snapshot,
    held:ProductionHeartbeatV1,
    http:Client,
}

impl ControlledModelMaintenanceV1<'_>{
    fn renew(&mut self)->Result<crate::core::node_control_client_v1::FreshControl,String>{
        self.renew_start_v190(true)
    }

    fn renew_start_v190(&mut self,maintenance:bool)
        ->Result<crate::core::node_control_client_v1::FreshControl,String>{
        use crate::core::node_control_v1::LocalIntent;
        if !controlled_local_running_v1(self.stop){
            return Err("maintenance_local_stop".into());
        }
        #[cfg(target_os="linux")]
        crate::core::linux_update_v181::ensure_start_allowed_v181(true)?;
        send_heartbeat(&self.http,self.auth_client,self.auth,&self.held)?;
        let fresh=self.client.poll(self.store,self.wallet,self.key,
            &self.auth.access_token,LocalIntent::Running)?;
        if fresh.snapshot!=self.expected||!fresh.fresh()
            ||(maintenance&&!fresh.maintenance_granted())
            ||(!maintenance&&fresh.snapshot.mode!=crate::core::node_control_v1::Mode::Active)
            ||!controlled_local_running_v1(self.stop){
            return Err("maintenance_authorization_changed".into());
        }
        Ok(fresh)
    }

    fn run<T:Send>(&mut self,
        work:impl FnOnce(Arc<AtomicBool>)->Result<T,String>+Send,
    )->Result<T,String>{
        let stop=self.stop;
        monitor_maintenance_job_v1(Duration::from_secs(5),
            ||controlled_local_running_v1(stop),
            ||self.renew().map(|_|()),work)
    }

    fn run_start_v190<T:Send>(&mut self,maintenance:bool,
        work:impl FnOnce(Arc<AtomicBool>)->Result<T,String>+Send,
    )->Result<T,String>{
        let stop=self.stop;
        monitor_maintenance_job_v1(Duration::from_secs(5),
            ||controlled_local_running_v1(stop),
            ||self.renew_start_v190(maintenance).map(|_|()),work)
    }

    fn started(&mut self)->Result<(),String>{
        use crate::core::node_control_v1::LocalIntent;
        let fresh=self.renew()?;
        self.client.report(self.store,&fresh,self.wallet,self.key,
            &self.auth.access_token,LocalIntent::Running,"started",
            self.held.model_id.as_deref().ok_or("maintenance_model_missing")?,
            self.held.metadata.runtime_sha256.as_deref()
                .ok_or("maintenance_release_missing")?)
    }
}

fn controlled_refresh_dispatch_auth_v1(
    auth:&mut crate::core::production_task_http::LocalAuth
)->bool{
    match read_auth(){
        Ok(next) if next.provider_email==auth.provider_email
            && !next.access_token.is_empty()=>{
            *auth=next;
            true
        }
        _=>false,
    }
}

fn controlled_local_running_v1(stop:&AtomicBool)->bool {
    use crate::core::desired_state::{effective_desired_node_state_v1,DesiredNodeStateV1};
    !stop.load(Ordering::Acquire)
        && effective_desired_node_state_v1().desired_state==DesiredNodeStateV1::Running
}

fn controlled_held_heartbeat_v1(base:&ProductionHeartbeatV1)->ProductionHeartbeatV1 {
    let mut h=base.clone();
    h.status="offline".into();
    h.model_status="runtime_unavailable".into();
    h.current_task_ids.clear();
    h.capabilities.clear();
    h.eligible_model_capabilities.clear();
    h.models_available.clear();
    h.metadata.model_capacity_v1.clear();
    h
}

fn verified_idle_runtime_config_v177(
    state:&NodeState,id:&str
)->Result<(LlamaProcessConfig,String),String>{
    use crate::core::signed_model_registry as registry;
        let model = state.models.iter().find(|m| m.selected_model == id
            && m.status == "ready"
            && m.capacity_status == crate::core::capacity::CapacityStatus::Certified
            && m.certified_concurrency.unwrap_or(0) > 0)
            .ok_or_else(|| "model_migration_target_not_certified".to_string())?;
        let definition = registry::signed_model_definition_v171(id)
            .ok_or_else(|| "model_migration_definition_missing".to_string())?;
        let model_path = resolve_active_model_path_v1(id)?;
        let path = std::path::Path::new(&model_path);
        let filename = path.file_name().and_then(|s| s.to_str())
            .ok_or_else(|| "model_migration_filename_missing".to_string())?;
        let artifact = definition.artifacts.iter().find(|a|
            a.artifact_role == "model" && a.filename == filename)
            .ok_or_else(|| "model_migration_artifact_missing".to_string())?;
        if !crate::core::certificate_match::sha256_file(path)?
            .eq_ignore_ascii_case(&artifact.sha256) {
            return Err("model_migration_artifact_hash_mismatch".into());
        }
        Ok((execution_config_for_certified_model_v1(model_path, &model.acceleration, id)?,
            model.acceleration.clone()))
}

fn controlled_restart_identity_v1(
    config:&LlamaProcessConfig,model:&str,acceleration:&str,slots:u16,
)->Result<String,String>{
    let d=crate::core::signed_model_registry::signed_model_definition_v171(model)
        .ok_or("maintenance_signed_definition_missing")?;
    let filename=config.model_path.file_name().and_then(|v|v.to_str())
        .ok_or("maintenance_model_filename_missing")?;
    let artifact=d.artifacts.iter().find(|a|
        a.artifact_role=="model"&&a.filename==filename)
        .ok_or("maintenance_signed_artifact_missing")?;
    if config.lora_adapter_path.is_some(){
        return Err("maintenance_company_adapter_unsupported".into());
    }
    let runtime_sha=crate::core::certificate_match::sha256_file(&config.executable)?;
    let projector_sha=config.vision_projector_path.as_ref()
        .map(|p|crate::core::certificate_match::sha256_file(p))
        .transpose()?;
    let identity=json!({
        "model":model,"artifactId":d.artifact_id,
        "modelSha256":artifact.sha256,"quantization":d.quantization,
        "runtimeSha256":runtime_sha,"acceleration":acceleration,
        "slots":slots,"context":config.context_tokens,
        "threads":config.threads,"gpuLayers":config.gpu_layers,
        "projectorSha256":projector_sha
    });
    let raw=serde_json::to_vec(&identity).map_err(|_|"maintenance_identity_encode")?;
    Ok(crate::core::node_control_wire_v1::digest(&raw))
}

fn controlled_activated_identity_v1(
    state:&NodeState,selected:&str,config:&LlamaProcessConfig,
    acceleration:&str,slots:u16,base:&str,
)->Result<String,String>{
    let model=state.models.iter().find(|m|m.selected_model==selected
        &&m.capacity_status==crate::core::capacity::CapacityStatus::Certified)
        .ok_or("activation_certificate_missing")?;
    let layout=crate::runtime::context_planner_v1::probe_slot_layout_v1(
        base,&config.model_path)?;
    if layout.len()<usize::from(slots){
        return Err("activation_slot_capacity_changed".into());
    }
    if let Some(fit)=model.native_fit_v1.as_ref(){
        if !fit.valid(slots)||fit.slots!=layout{
            return Err("activation_fitted_layout_changed".into());
        }
    }
    let identity=json!({
        "hardwareId":state.hardware_identity.hardware_id,
        "runtimeIdentity":controlled_restart_identity_v1(
            config,selected,acceleration,slots)?,
        "fittedCertificate":model.native_fit_v1.as_ref(),
        "slotLayout":layout
    });
    let raw=serde_json::to_vec(&identity).map_err(|_|"activation_identity_encode")?;
    Ok(crate::core::node_control_wire_v1::digest(&raw))
}

fn check_refresh_registry_v1(
    previous:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    fresh:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    state:&NodeState,
    target:&crate::core::signed_model_registry::SignedModelDefinitionV1,
)->Result<(),String>{
    if fresh.payload.issued_at_unix<previous.payload.issued_at_unix
        || !compatible_runtime_registry_v190(&previous,&fresh,&state.models){
        return Err("idle_registry_changed".into());
    }
    let next=fresh.payload.models.iter().find(|d|d.selected_model==target.selected_model)
        .ok_or("idle_target_no_longer_approved")?;
    let mut pinned=target.clone();
    pinned.priority=next.priority;
    if &pinned!=next || !crate::core::model_provisioning::idle_text_definition_allowed_v1(
        next,fresh,state.hardware.total_memory_bytes){
        return Err("idle_target_definition_changed".into());
    }
    Ok(())
}

struct ControlledRefreshActivationV1{
    state:NodeState,
    selected:String,
    acceleration:String,
    limit:u16,
    heartbeat:ProductionHeartbeatV1,
    runtime:ManagedRuntimeV1,
    local:ProductionLlamaClient,
}

fn controlled_periodic_model_upgrade_v1(
    state:&NodeState,current:&str,
)->Result<bool,String>{
    use crate::core::{signed_model_registry as registry,
        model_provisioning as provisioning};
    let previous=registry::active_or_cached_model_registry_v171()
        .ok_or("periodic_previous_registry_missing")?;
    let fresh=registry::fetch_signed_model_registry_v171()?;
    if fresh.payload.issued_at_unix<previous.payload.issued_at_unix
        ||!compatible_runtime_registry_v190(&previous,&fresh,&state.models){
        return Err("periodic_registry_recertification_required".into());
    }
    let recommendation=fetch_model_recommendation_v1(
        "https://api.edgeswarm.io",&model_recommendation_payload_v1(state))?;
    #[cfg(any(target_os="linux",windows))]
    if matches!(recommendation.runtime.as_str(),"zinc"|"gizinfer"){
        let p=provisioning::approved_engine_profile_v190(&recommendation,&fresh)?;
        p.require_production_v190()?;
        let upgrade=p.selected_model!=current
            &&state.hardware.total_memory_bytes>=p.min_available_ram_bytes;
        registry::install_verified_model_registry_v171(fresh);
        return Ok(upgrade);
    }
    let returning_from_engine=fresh.payload.engine_profiles_v190.iter()
        .any(|p|p.selected_model==current&&p.for_this_host());
    let (target,package)=if returning_from_engine{
        provisioning::select_legacy_return_target_v190(
            &recommendation,&fresh,state)?
    }else{
        provisioning::select_idle_refresh_target_v1(
            &recommendation,&fresh,current,state.hardware.total_memory_bytes)?
    };
    let upgrade=target.selected_model!=current&&(returning_from_engine||package.is_some());
    registry::install_verified_model_registry_v171(fresh);
    Ok(upgrade)
}

fn execute_controlled_model_refresh_v1(
    m:&mut ControlledModelMaintenanceV1<'_>,
    journal:&crate::core::idle_provisioning_v1::JournalStore,
    state:&NodeState,current:&str,
    managed:&mut Option<ManagedRuntimeV1>,
    local:&mut Option<ProductionLlamaClient>,
    single_task:bool,
)->Result<ControlledRefreshActivationV1,String>{
    use crate::core::{model_provisioning as provisioning,
        signed_model_registry as registry,
        idle_provisioning_v1::{Record,Stage},
        node_control_v1::Operation};
    let previous=registry::active_or_cached_model_registry_v171()
        .ok_or("idle_previous_registry_missing")?;
    let signed=m.run(|_|registry::fetch_signed_model_registry_v171())?;
    if signed.payload.issued_at_unix<previous.payload.issued_at_unix
        || !compatible_runtime_registry_v190(&previous,&signed,&state.models){
        return Err("idle_existing_definitions_changed".into());
    }
    let ram=state.hardware.total_memory_bytes;
    let payload=model_recommendation_payload_v1(state);
    let recommendation=m.run(|_|fetch_model_recommendation_v1(
        "https://api.edgeswarm.io",&payload))?;
    #[cfg(any(target_os="linux",windows))]
    if matches!(recommendation.runtime.as_str(),"zinc"|"gizinfer"){
        return engine_v190::refresh(m,journal,state,current,managed,local,
            &signed,&recommendation);
    }
    let returning_from_engine=signed.payload.engine_profiles_v190.iter()
        .any(|p|p.selected_model==current&&p.for_this_host());
    let (target,package)=if returning_from_engine{
        provisioning::select_legacy_return_target_v190(
            &recommendation,&signed,state)?
    }else{
        provisioning::select_idle_refresh_target_v1(
            &recommendation,&signed,current,ram)?
    };
    let selected=target.selected_model.clone();
    registry::install_verified_model_registry_v171(signed.clone());
    let prior_identity=m.run(|_|{
        #[cfg(any(target_os="linux",windows))]
        if let Some(old)=engine_v190::profile(&signed,current){
            return engine_v190::identity(old,state);
        }
        let (config,acceleration)=verified_idle_runtime_config_v177(state,current)?;
        controlled_restart_identity_v1(&config,current,&acceleration,
            certified_concurrency_for_model_v1(state,current))
    })?;
    let needs_cert=!state.models.iter().any(|d|
        d.selected_model==selected && d.status=="ready"
        && d.capacity_status==crate::core::capacity::CapacityStatus::Certified
        && d.certified_concurrency.unwrap_or(0)>0);
    let (planned,acceleration)=if needs_cert{
        let config=LlamaProcessConfig::for_model(
            provisioning::model_root_v1().join(&target.artifacts[0].filename))?;
        let acceleration=runtime_acceleration_for_config_v1(&config);
        (config,acceleration)
    }else{
        m.run(|_|verified_idle_runtime_config_v177(state,&selected))?
    };
    let identity=m.run(|_|controlled_restart_identity_v1(
        &planned,&selected,&acceleration,0))?;
    let fresh=m.renew()?;
    let record=Record{
        hardware_id:fresh.snapshot.hardware_id.clone(),
        revision:fresh.snapshot.revision,
        command_id:fresh.snapshot.command_id.clone().ok_or("idle_command_id_missing")?,
        target_model:selected.clone(),operation:Operation::RefreshModels,
        target_identity:identity.clone(),prior_identity:Some(prior_identity),
        activation_identity:None,
        stage:Stage::Started,
    };
    journal.append(record.clone())?;
    m.started()?;
    m.renew()?;
    *local=None;
    if let Some(runtime)=managed.as_mut(){runtime.stop_verified_v1()?;}
    *managed=None;

    let mut approved=signed;
    if needs_cert{
        let package=package.ok_or("idle_new_model_not_recommended")?;
        let staged=m.run(|cancel|provisioning::stage_idle_model_pack_v1(
            package,&approved,ram,cancel))?;
        let fresh=m.run(|_|registry::fetch_signed_model_registry_v171())?;
        check_refresh_registry_v1(&approved,&fresh,state,&target)?;
        registry::install_verified_model_registry_v171(fresh.clone());
        let installed=m.run(|cancel|provisioning::publish_idle_model_pack_v1(
            &staged,&fresh,ram,cancel))?;
        if installed.len()!=1 || std::fs::canonicalize(&installed[0]).ok()
            !=std::fs::canonicalize(&planned.model_path).ok(){
            return Err("idle_install_path_mismatch".into());
        }
        approved=fresh;
    }
    journal.append(record.with_stage(Stage::Verified))?;
    if needs_cert{
        let model=planned.model_path.to_str().ok_or("idle_model_path_invalid")?.to_string();
        let runtime=planned.executable.to_str().ok_or("idle_runtime_path_invalid")?.to_string();
        m.run(|cancel|crate::core::real_capacity_certification::
            certify_model_path_guarded_v1(model,runtime,Some(cancel)))?;
    }
    let fresh=m.run(|_|registry::fetch_signed_model_registry_v171())?;
    check_refresh_registry_v1(&approved,&fresh,state,&target)?;
    registry::install_verified_model_registry_v171(fresh);
    let (next_state,config,actual_acceleration,slots)=m.run(|_|{
        let next=NodeState::detect();
        let (config,acceleration)=verified_idle_runtime_config_v177(&next,&selected)?;
        if controlled_restart_identity_v1(&config,&selected,&acceleration,0)?!=identity{
            return Err("idle_certified_runtime_identity_changed".into());
        }
        if std::fs::canonicalize(&config.model_path).ok()
            !=std::fs::canonicalize(&planned.model_path).ok(){
            return Err("idle_certified_model_path_changed".into());
        }
        let slots=certified_concurrency_for_model_v1(&next,&selected);
        Ok((next,config,acceleration,slots))
    })?;
    journal.append(record.with_stage(Stage::Certified))?;
    let (runtime,local)=m.run(|cancel|{
        start_certified_controlled_runtime_v1(
            &next_state,&selected,&config,&actual_acceleration,slots,
            ||if cancel.load(Ordering::Acquire){
                Err("idle_activation_cancelled".into())
            }else{Ok(())})
    })?;
    let mut heartbeat=ProductionHeartbeatV1::from_node_state(
        &next_state,env!("CARGO_PKG_VERSION"),"laptop",&[]);
    let mut limit=apply_active_model_heartbeat_v1(&mut heartbeat,&next_state,&selected)?;
    if single_task{limit=1;}
    heartbeat.concurrency_limit=limit;
    heartbeat.runtime_acceleration=actual_acceleration.clone();
    m.renew()?;
    let base=runtime.base_url().to_string();
    let activation_identity=m.run(|_|controlled_activated_identity_v1(
        &next_state,&selected,&config,&actual_acceleration,slots,&base))?;
    m.renew()?;
    journal.append(record.activated(activation_identity))?;
    Ok(ControlledRefreshActivationV1{
        state:next_state,selected,acceleration:actual_acceleration,
        limit,heartbeat,runtime,local,
    })
}

fn prepare_idle_model_migration_v177(
    state: &NodeState,
    current: &str,
) -> Result<(Option<IdleModelMigrationV177>,
    crate::core::signed_model_registry::VerifiedSignedModelRegistryV1), String> {
    use crate::core::signed_model_registry as registry;
    let previous = registry::active_or_cached_model_registry_v171()
        .ok_or_else(|| "model_migration_current_registry_missing".to_string())?;
    // Network only: an expired or unreachable registry must not authorize
    // a new model selection from the fallback built-in table.
    let fresh = registry::fetch_signed_model_registry_v171()?;
    if fresh.payload.issued_at_unix < previous.payload.issued_at_unix {
        return Err("model_migration_stale_registry".into());
    }
    if !compatible_runtime_registry_v190(&previous,&fresh,&state.models) {
        return Err("model_migration_definition_requires_recertification".into());
    }
    registry::install_verified_model_registry_v171(fresh.clone());
    if rebalance192::enabled(){return Ok((None,fresh));}
    let Some(target) = crate::core::execution_model::primary_certified_model(state) else {
        return Ok((None, fresh));
    };
    if target.selected_model == current {
        return Ok((None, fresh));
    }
    let (target_config, target_acceleration) = verified_idle_runtime_config_v177(state,&target.selected_model)?;
    let (fallback_config, fallback_acceleration) = verified_idle_runtime_config_v177(state,current)?;
    Ok((Some(IdleModelMigrationV177 {
        target: target.selected_model, target_config, target_acceleration,
        fallback_config, fallback_acceleration,
    }), fresh))
}

fn start_checked_idle_runtime_v177(
    config: &LlamaProcessConfig,
    acceleration: &str,
    expected_slots: u16,
) -> Result<(ManagedRuntimeV1, ProductionLlamaClient), String> {
    start_checked_idle_runtime_guarded_v1(config,acceleration,expected_slots,||Ok(()))
}

fn start_certified_controlled_runtime_v1(
    state:&NodeState,selected:&str,config:&LlamaProcessConfig,
    acceleration:&str,slots:u16,mut check:impl FnMut()->Result<(),String>,
)->Result<(ManagedRuntimeV1,ProductionLlamaClient),String>{
    use crate::runtime::context_planner_v1 as context_fit;
    let model=state.models.iter().find(|m|m.selected_model==selected
        &&m.capacity_status==crate::core::capacity::CapacityStatus::Certified)
        .ok_or("controlled_runtime_certificate_missing")?;
    let fit=model.native_fit_v1.as_ref();
    if let Some(f)=fit{
        let definition=crate::core::signed_model_registry::signed_model_definition_v171(selected)
            .ok_or("native_fit_signed_definition_missing")?;
        if !f.valid(slots)||f.hardware_id!=state.hardware_identity.hardware_id
            ||f.threads!=config.threads||f.gpu_layers!=config.gpu_layers
            ||context_fit::native_fit_floor_v1(&definition)!=Some(f.minimum_per_slot)
            ||!definition.artifacts.iter().any(|a|a.artifact_role=="model"&&
                a.sha256.eq_ignore_ascii_case(&f.model_sha256))
            ||crate::core::certificate_match::sha256_file_guarded_v1(
                &config.executable,&mut check)?!=f.runtime_sha256{
            return Err("native_fit_certificate_identity_mismatch".into());
        }
    }
    start_checked_idle_runtime_profile_v1(config,acceleration,slots,fit,check)
}

fn start_checked_idle_runtime_guarded_v1(
    config:&LlamaProcessConfig,acceleration:&str,expected_slots:u16,
    mut check:impl FnMut()->Result<(),String>,
)->Result<(ManagedRuntimeV1,ProductionLlamaClient),String>{
    start_checked_idle_runtime_profile_v1(config,acceleration,expected_slots,None,&mut check)
}

fn start_checked_idle_runtime_profile_v1(
    config:&LlamaProcessConfig,acceleration:&str,expected_slots:u16,
    fit:Option<&crate::runtime::context_planner_v1::NativeFitEvidenceV1>,
    mut check:impl FnMut()->Result<(),String>,
)->Result<(ManagedRuntimeV1,ProductionLlamaClient),String>{
    let runtime=if let Some(f)=fit{
        ManagedRuntimeV1::start_context_fitted_v1(config,f.minimum_per_slot,&mut check)?
    }else{
        ManagedRuntimeV1::start_guarded_v1(Engine::LlamaCpp,config,&mut check)?
    };
    check()?;
    if runtime.acceleration() != acceleration {
        return Err("model_migration_acceleration_mismatch".into());
    }
    let base = runtime.base_url().to_string();
    let llama = ProductionLlamaClient::new_owned_v190(&runtime)?;
    llama.health_check()?;
    let http = Client::builder().no_proxy().timeout(Duration::from_secs(5))
        .build().map_err(|_| "model_migration_health_client_failed".to_string())?;
    let props: Value = http.get(format!("{base}/props")).send()
        .and_then(|r| r.error_for_status()).and_then(|r| r.json())
        .map_err(|_| "model_migration_props_unavailable".to_string())?;
    let actual = props["model_path"].as_str()
        .ok_or_else(|| "model_migration_runtime_model_missing".to_string())?;
    if std::fs::canonicalize(actual).ok() != Some(std::fs::canonicalize(&config.model_path)
        .map_err(|_| "model_migration_expected_path_invalid".to_string())?) {
        return Err("model_migration_runtime_model_mismatch".into());
    }
    if crate::core::real_capacity_certification::reported_runtime_slot_count_v1(&base)?
        < expected_slots {
        return Err("model_migration_runtime_slots_insufficient".into());
    }
    if let Some(f)=fit{
        let actual=crate::runtime::context_planner_v1::probe_slot_layout_v1(
            &base,&config.model_path)?;
        if actual!=f.slots{
            return Err("native_fit_runtime_requires_recertification".into());
        }
        println!("NATIVE_FIT_CERTIFIED_ALLOCATION=PASS");
    }
    check()?;
    Ok((runtime, llama))
}

// The migration RPC is a withdrawal-only fence; it does not set the
// active model. For retirement, pass the unchanged active replacement as
// "from" and the certified standby being retired as "to". The same device
// lock verifies both identities and excludes reserved or active work.
#[cfg(target_os = "windows")]
fn retire_idle_model_v177(
    registry: &crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    state: &NodeState,
    active: &str,
    runtime: &ManagedRuntimeV1,
    llama: &ProductionLlamaClient,
    heartbeat: &mut ProductionHeartbeatV1,
    http: &Client,
    auth_client: &SupabaseAuthClient,
    auth: &mut crate::core::production_task_http::LocalAuth,
    hardware: &str,
    worker: &str,
    stop: &AtomicBool,
) -> Result<bool, String> {
    use crate::core::windows_model_retirement_v177 as retirement;
    let preflight = (|| -> Result<_, String> {
        let active_path = if registry.payload.windows_model_retirements_v177.is_empty() {
            // A fresh cancellation clears any old grace state without probing.
            std::path::PathBuf::new()
        } else {
            llama.health_check()?;
            let client = Client::builder().no_proxy().timeout(Duration::from_secs(5))
                .build().map_err(|_| "retirement_health_client_failed".to_string())?;
            let props: Value = client.get(format!("{}/props", runtime.base_url())).send()
                .and_then(|r| r.error_for_status()).and_then(|r| r.json())
                .map_err(|_| "retirement_runtime_props_unavailable".to_string())?;
            std::path::PathBuf::from(props["model_path"].as_str()
                .ok_or("retirement_active_model_path_missing")?)
        };
        retirement::observe(registry, state, active, &active_path)
    })();
    let candidate = match preflight {
        Ok(Some(candidate)) => candidate,
        Ok(None) => return Ok(false),
        Err(error) => {
            println!("MODEL_RETIREMENT_PREFLIGHT_DEFERRED={error}");
            // No assignment withdrawal occurred. Invalidate grace and keep
            // normal customer inference independent of retirement bookkeeping.
            if let Err(reset_error) = retirement::note_activation("") {
                println!("MODEL_RETIREMENT_GRACE_RESET_FAILED={reset_error}");
            }
            return Ok(false);
        }
    };
    heartbeat.refresh_update_lifecycle_v1();
    if heartbeat.status != "online" || stop.load(Ordering::Acquire)
        || heartbeat.model_id.as_deref() != Some(active) {
        return Ok(false);
    }
    if let Err(error) = send_heartbeat(http, auth_client, auth, heartbeat) {
        println!("MODEL_RETIREMENT_HEARTBEAT_DEFERRED={error}");
        return Ok(false);
    }
    let grant = crate::core::production_task_http::begin_idle_model_migration_v1(
        http, auth_client, auth, hardware, worker, active, &candidate.retired_model);
    match grant {
        Ok(false) => return Ok(false),
        Err(error) => {
            // A lost reply might already have withdrawn the device.
            send_heartbeat(http, auth_client, auth, heartbeat)?;
            println!("MODEL_RETIREMENT_PERMIT_ERROR={error}");
            return Ok(false);
        }
        Ok(true) => {}
    }
    if stop.load(Ordering::Acquire) { return Ok(false); }
    let retired = candidate.retired_model.clone();
    let result = llama.health_check().and_then(|_| candidate.delete_after_withdrawal(stop));
    match result {
        Ok(bytes) => {
            println!("MODEL_RETIRED={retired} BYTES_FREED={bytes}");
            // Caller rebuilds the certified roster before readmission.
            Ok(true)
        }
        Err(error) => {
            println!("MODEL_RETIREMENT_DEFERRED={error}");
            // The replacement is unchanged. Do not advertise it until its
            // runtime is healthy; a failed health check keeps the fence shut.
            llama.health_check()?;
            send_heartbeat(http, auth_client, auth, heartbeat)?;
            Ok(false)
        }
    }
}

#[cfg(target_os = "windows")]
fn note_retirement_activation_v177(active: &str, enabled: &mut bool) {
    if let Err(error) = crate::core::windows_model_retirement_v177::note_activation(active) {
        // Retirement bookkeeping must never block ordinary inference.
        *enabled = false;
        println!("MODEL_RETIREMENT_DISABLED={error}");
    }
}

#[cfg(target_os = "macos")]
fn retire_idle_model_v177(
    registry: &crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
    state: &NodeState,
    active: &str,
    runtime: &ManagedRuntimeV1,
    llama: &ProductionLlamaClient,
    heartbeat: &mut ProductionHeartbeatV1,
    http: &Client,
    auth_client: &SupabaseAuthClient,
    auth: &mut crate::core::production_task_http::LocalAuth,
    hardware: &str,
    worker: &str,
    stop: &AtomicBool,
) -> Result<bool, String> {
    use crate::core::macos_model_retirement_v177 as retirement;
    let preflight = (|| -> Result<_, String> {
        let active_path = if registry.payload.macos_model_retirements_v177.is_empty() {
            // A fresh cancellation clears any old grace state without probing.
            std::path::PathBuf::new()
        } else {
            llama.health_check()?;
            let client = Client::builder().no_proxy().timeout(Duration::from_secs(5))
                .build().map_err(|_| "retirement_health_client_failed".to_string())?;
            let props: Value = client.get(format!("{}/props", runtime.base_url())).send()
                .and_then(|r| r.error_for_status()).and_then(|r| r.json())
                .map_err(|_| "retirement_runtime_props_unavailable".to_string())?;
            std::path::PathBuf::from(props["model_path"].as_str()
                .ok_or("retirement_active_model_path_missing")?)
        };
        retirement::observe(registry, state, active, &active_path)
    })();
    let candidate = match preflight {
        Ok(Some(candidate)) => candidate,
        Ok(None) => return Ok(false),
        Err(error) => {
            println!("MODEL_RETIREMENT_PREFLIGHT_DEFERRED={error}");
            // No assignment withdrawal occurred. Invalidate grace and keep
            // normal customer inference independent of retirement bookkeeping.
            if let Err(reset_error) = retirement::note_activation("") {
                println!("MODEL_RETIREMENT_GRACE_RESET_FAILED={reset_error}");
            }
            return Ok(false);
        }
    };
    heartbeat.refresh_update_lifecycle_v1();
    if heartbeat.status != "online" || stop.load(Ordering::Acquire)
        || heartbeat.model_id.as_deref() != Some(active) {
        return Ok(false);
    }
    if let Err(error) = send_heartbeat(http, auth_client, auth, heartbeat) {
        println!("MODEL_RETIREMENT_HEARTBEAT_DEFERRED={error}");
        return Ok(false);
    }
    let grant = crate::core::production_task_http::begin_idle_model_migration_v1(
        http, auth_client, auth, hardware, worker, active, &candidate.retired_model);
    match grant {
        Ok(false) => return Ok(false),
        Err(error) => {
            // A lost reply might already have withdrawn the device.
            send_heartbeat(http, auth_client, auth, heartbeat)?;
            println!("MODEL_RETIREMENT_PERMIT_ERROR={error}");
            return Ok(false);
        }
        Ok(true) => {}
    }
    if stop.load(Ordering::Acquire) { return Ok(false); }
    let retired = candidate.retired_model.clone();
    let result = llama.health_check().and_then(|_| candidate.delete_after_withdrawal(stop));
    match result {
        Ok(bytes) => {
            println!("MODEL_RETIRED={retired} BYTES_FREED={bytes}");
            // Caller rebuilds the certified roster before readmission.
            Ok(true)
        }
        Err(error) => {
            println!("MODEL_RETIREMENT_DEFERRED={error}");
            // The replacement is unchanged. Do not advertise it until its
            // runtime is healthy; a failed health check keeps the fence shut.
            llama.health_check()?;
            send_heartbeat(http, auth_client, auth, heartbeat)?;
            Ok(false)
        }
    }
}

#[cfg(target_os = "macos")]
fn note_retirement_activation_v177(active: &str, enabled: &mut bool) {
    if let Err(error) = crate::core::macos_model_retirement_v177::note_activation(active) {
        // Retirement bookkeeping must never block ordinary inference.
        *enabled = false;
        println!("MODEL_RETIREMENT_DISABLED={error}");
    }
}

pub fn run_node_service(
    stop: Arc<AtomicBool>,
    mut wallet_password: Zeroizing<String>,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    crate::core::linux_update_v181::ensure_start_allowed_v181(false)?;
    let auth_client = SupabaseAuthClient::from_env()?;
    auth_client.ensure_valid_session(true)?;

    let mut auth = read_auth()?;

    let signed_registry_ready_v171 =
        crate::core::signed_model_registry::
            refresh_active_model_registry_v171();

    println!(
        "SIGNED_MODEL_REGISTRY_ACTIVE={signed_registry_ready_v171}"
    );

    let mut state =
        NodeState::detect();
    let hardware = state.hardware_identity.hardware_id.clone();

    let public_wallet = WalletPublicIdentity::load_default()?;

    if public_wallet.hardware_id != hardware {
        return Err("wallet_hardware_mismatch".into());
    }

    let heartbeat_only = env::var("EDGESWARM_HEARTBEAT_ONLY")
        .map(|value| value.trim() == "1")
        .unwrap_or(false);

    // Heartbeat-only mode advertises exactly what NodeState has
    // actually validated/certified, then exits before wallet unlock,
    // runtime startup, or /get-jobs.
    if heartbeat_only {
        #[cfg(target_os = "linux")]
        crate::core::linux_update_v181::ensure_start_allowed_v181(true)?;
        let heartbeat = ProductionHeartbeatV1::from_node_state(
            &state,
            env!("CARGO_PKG_VERSION"),
            "laptop",
            &[],
        );

        let capability_mode = if heartbeat.eligible_model_capabilities.is_empty() {
            "deterministic_only"
        } else {
            "neural_ready"
        };

        let http = Client::builder()
            .timeout(Duration::from_secs(65))
            .build()
            .map_err(|_| "backend_http_client_failed".to_string())?;

        let status = send_heartbeat(&http, &auth_client, &mut auth, &heartbeat)?;

        println!("READINESS_HEARTBEAT_HTTP_STATUS={status}");
        println!("HEARTBEAT_ONLY_MODE=true");
        println!("NODE_CAPABILITY_MODE={capability_mode}");

        if let Some(model) = heartbeat.model_id.as_deref() {
            println!("ADVERTISED_MODEL={model}");
        }

        if let Some(capability) = heartbeat.model_capability.as_deref() {
            println!("ADVERTISED_MODEL_CAPABILITY={capability}");
        }

        println!("ADVERTISED_CONCURRENCY={}", heartbeat.concurrency_limit);
        println!("WALLET_UNLOCKED=false");
        println!("NEURAL_RUNTIME_STARTED=false");
        println!("HEARTBEAT_SENT=true");
        println!("GET_JOBS_CALLED=false");
        println!("TASK_CLAIMED=false");
        println!("RESULT_SUBMITTED=false");

        return Ok(());
    }

    let _node_service_instance_lock = acquire_node_service_instance_lock_v1()?;

    println!("NODE_SERVICE_INSTANCE_LOCK_ACQUIRED=true");

    let wallet_client = WorkerWalletClient::from_env()?;
    let rows = wallet_client.rows_for_email(&auth.access_token, &auth.provider_email)?;

    let row_index = match select_wallet_row(&rows, &hardware)? {
        WalletRowDecision::ExactDevice { row_index } => row_index,
        WalletRowDecision::ClaimLegacy { .. } => return Err("runner_refuses_legacy_wallet".into()),
        WalletRowDecision::CreateDevice => return Err("runner_refuses_wallet_creation".into()),
    };

    let private_key = Zeroizing::new(wallet_vault::decrypt(
        &rows[row_index].private_key,
        wallet_password.as_str(),
        &auth.provider_email,
    )?);

    // Wallet unlock material is no longer needed once the device
    // private key has been decrypted. Remove this service copy now.
    wallet_password.zeroize();

    let recovered = DeviceWallet::from_private_key(private_key.as_str())?;

    if !recovered
        .wallet_address()
        .eq_ignore_ascii_case(&public_wallet.wallet_address)
    {
        return Err("wallet_unlock_identity_mismatch".into());
    }

    println!("WALLET_UNLOCKED=true");
    #[cfg(windows)]
    let _windows_control=engine_v190::windows_control_scope(
        &state,&stop,&hardware,&public_wallet.wallet_address.to_ascii_lowercase(),
        private_key.as_str(),&auth.access_token)?;
    let control_session_v1 = if crate::core::controlled_execution_v1::enabled() {
        use crate::core::node_control_client_v1::{ControlClient,ControlStore};
        let signer=crate::core::controlled_execution_v1::approved_control_signer()
            .ok_or("controlled_signer_not_approved")?;
        let root=crate::adapters::app_data_dir().join("node-control-v1");
        Some((ControlClient::new_https("https://api.edgeswarm.io/","api.edgeswarm.io")?,
            ControlStore::open(&root,&hardware,signer)?))
    } else { None };

    if control_session_v1.is_some() {
        if crate::core::production_task_http::api_base()!="https://api.edgeswarm.io" {
            return Err("controlled_backend_origin_not_approved".into());
        }
        if env::var("EDGESWARM_LLAMA_BASE_URL").ok().is_some_and(|v|!v.trim().is_empty()) {
            return Err("controlled_external_runtime_not_owned".into());
        }
        if !controlled_local_running_v1(&stop) { return Ok(()); }
    }


    let mut base_heartbeat =
        ProductionHeartbeatV1::from_node_state(&state, env!("CARGO_PKG_VERSION"), "laptop", &[]);

    if control_session_v1.is_none() {
    // MODEL_PACK_STARTUP_SYNC_V171
    // Existing certified execution remains
    // available if optional pack migration
    // cannot complete.
    let existing_model_before_sync_v171 =
        base_heartbeat.model_id.is_some();

    let pack_sync_v171 = if rebalance192::startup(&hardware)?.is_some() ||
        (rebalance192::enabled() && existing_model_before_sync_v171) {
        Ok(false)
    }else{sync_recommended_model_pack_v171(&state,&stop)};

    match pack_sync_v171 {
        Ok(true) => {
            state = NodeState::detect();

            base_heartbeat =
                ProductionHeartbeatV1::
                    from_node_state(
                        &state,
                        env!(
                            "CARGO_PKG_VERSION"
                        ),
                        "laptop",
                        &[],
                    );

            println!(
                "MODEL_STATE_REFRESHED=true"
            );
        }

        Ok(false) => {}

        Err(error)
            if existing_model_before_sync_v171 =>
        {
            println!(
                "MODEL_PACK_SYNC_DEFERRED=true"
            );

            println!(
                "MODEL_PACK_SYNC_ERROR={error}"
            );

            println!(
                "EXISTING_CERTIFIED_MODEL_PRESERVED=true"
            );
        }

        Err(error) => {
            return Err(error);
        }
    }

    // AUTOMATIC_CAPACITY_CERTIFICATION_V1
    // Only models lacking a valid certificate or requiring
    // revalidation are benchmarked. Valid certificates are reused.
    let auto_cert_models_v1 = state
        .models
        .iter()
        .filter(|model_v1| {
            matches!(
                model_v1.capacity_status,
                crate::core::capacity::CapacityStatus::Uncertified
                    | crate::core::capacity::CapacityStatus::RevalidationRequired
            )
        })
        .map(|model_v1| model_v1.selected_model.clone())
        .collect::<Vec<_>>();

    println!(
        "AUTOMATIC_CAPACITY_CERTIFICATION_REQUIRED={}",
        !auto_cert_models_v1.is_empty()
    );

    if !auto_cert_models_v1.is_empty() {
        let runtime_path_v1 =
            resolve_llama_server_path_v1()?
                .to_string_lossy()
                .to_string();

        set_model_download_stage_v1("certifying");

        let mut auto_cert_error_v1: Option<String> = None;

        for selected_model_v1 in auto_cert_models_v1 {
            if stop.load(Ordering::Acquire) { return Ok(()); }
            println!(
                "AUTOMATIC_CAPACITY_CERTIFICATION_MODEL={selected_model_v1}"
            );

            let result_v1 =
                resolve_active_model_path_v1(&selected_model_v1)
                    .and_then(|model_path_v1| {
                        certify_model_path_v1(
                            model_path_v1,
                            runtime_path_v1.clone(),
                        )
                    });

            if let Err(error_v1) = result_v1 {
                println!(
                    "AUTOMATIC_CAPACITY_CERTIFICATION_ERROR={error_v1}"
                );

                crate::core::certification_progress::
                    certification_error_v1(error_v1.clone());

                auto_cert_error_v1 = Some(error_v1);
                // Failed certification of one artifact must not suppress a different
                // artifact sharing its capability (e.g. the two 14B code pack models).
                if stop.load(Ordering::Acquire) { return Ok(()); }
                #[cfg(not(any(windows, target_os = "macos")))]
                break;
            }
        }

        if auto_cert_error_v1.is_some() {
            set_model_download_stage_v1("error");
        } else {
            set_model_download_stage_v1("ready");
        }

        state = NodeState::detect();

        base_heartbeat =
            ProductionHeartbeatV1::from_node_state(
                &state,
                env!("CARGO_PKG_VERSION"),
                "laptop",
                &[],
            );

        println!(
            "AUTOMATIC_CAPACITY_CERTIFICATION_COMPLETE={}",
            auto_cert_error_v1.is_none()
        );
    }

    // AUTOMATIC_VISION_CERTIFICATION_SUMMARY_V171
    // Vision-capable models certify themselves after normal
    // capacity certification and before any network advertisement.
    let vision_cert_summary_v171 =
        crate::core::vision_certification_v1::
            auto_certify_pending_vision_models_v171(
                &state
            );

    println!(
        "AUTOMATIC_VISION_CERTIFICATION_ATTEMPTED={}",
        vision_cert_summary_v171.attempted
    );

    println!(
        "AUTOMATIC_VISION_CERTIFICATION_PASSED={}",
        vision_cert_summary_v171.passed
    );

    println!(
        "AUTOMATIC_VISION_CERTIFICATION_FAILED={}",
        vision_cert_summary_v171.failed
    );

    // Rebuild the heartbeat after the certificate pass/fail.
    // Failed vision certification does not remove a model's
    // already-certified text capability.
    base_heartbeat =
        ProductionHeartbeatV1::from_node_state(
            &state,
            env!("CARGO_PKG_VERSION"),
            "laptop",
            &[],
        );

    }

    if stop.load(Ordering::Acquire) { return Ok(()); }
    #[cfg(any(all(windows,target_arch="x86_64"),all(target_os="macos",target_arch="aarch64")))]
    if control_session_v1.is_none() && signed_registry_ready_v171
        && env::var("EDGESWARM_RESIDENT_PROFILE").ok().as_deref() == Some("auto")
    {
        if !controlled_local_running_v1(&stop) { return Ok(()); }
        if let Some(mut pool) = desktop_pool_v191::Dispatch::open(&state, &base_heartbeat, &stop)? {
            desktop_pool_v191::serve(&mut pool,&state,&base_heartbeat,&auth_client,&mut auth,
                &public_wallet.wallet_address,private_key.as_str(),&stop)?;
            drop(pool);
            if !controlled_local_running_v1(&stop){return Ok(())}
            state=NodeState::detect();
            base_heartbeat=ProductionHeartbeatV1::from_node_state(&state,env!("CARGO_PKG_VERSION"),"laptop",&[]);
        }
        desktop_pool_v191::recover_single(&mut state, &mut base_heartbeat)?;
        if !controlled_local_running_v1(&stop) { return Ok(()); }
    }

    if control_session_v1.is_none(){
        if let Some(model)=rebalance192::startup(&hardware)?{
            rebalance192::restore_start(&state,&mut base_heartbeat,&model)?;
        }
    }
    let mut active_selected_model = base_heartbeat.model_id.clone();

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let mut retirement_bookkeeping_ok_v177 = true;
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    if let Some(active) = active_selected_model.as_deref() {
        note_retirement_activation_v177(active, &mut retirement_bookkeeping_ok_v177);
    }

    let mut active_capability = base_heartbeat.model_capability.clone();

    let mut active_runtime = base_heartbeat.runtime.clone();

    let mut runtime_acceleration = base_heartbeat.runtime_acceleration.clone();

    let neural_ready = active_selected_model.is_some()
        && active_capability
            .as_deref()
            .map(|capability| capability.starts_with("Neural-Inference"))
            .unwrap_or(false);

    let deterministic_ready = ["Exact-Extraction", "Data-Scraper", "Distributed-Compute"]
        .iter()
        .all(|required| {
            base_heartbeat
                .capabilities
                .iter()
                .any(|capability| capability == required)
        });

    if !neural_ready && !deterministic_ready {
        return Err("runner_no_executable_capabilities".into());
    }

    let mut poll_capabilities = base_heartbeat.capabilities.clone();

    let mut _managed_llama: Option<ManagedRuntimeV1> = None;

    // HIVE_DISPATCHER_RUNTIME_ISOLATION_V1
    // None is the clean base runtime. Some is an exact Company LoRA.
    let mut active_company_runtime_v1:
        Option<crate::core::company_model::CompanyModelRuntimeKeyV1> = None;

    let mut llama = if neural_ready && control_session_v1.is_none() {
        let llama_base_url = match env::var("EDGESWARM_LLAMA_BASE_URL") {
            Ok(value) if !value.trim().is_empty() => {
                println!("LLAMA_RUNTIME_OWNERSHIP=external");
                value
            }
            _ => {
                let selected_model = active_selected_model
                    .as_deref()
                    .ok_or_else(|| "active_model_missing".to_string())?;

                let model_path = resolve_active_model_path_v1(selected_model)?;

                println!("ACTIVE_EXECUTION_MODEL={selected_model}");

                let config =
                    execution_config_for_certified_model_v1(
                        model_path,
                        &runtime_acceleration,
                        selected_model,
                    )?;

                let runtime =
                    ManagedRuntimeV1::start(Engine::LlamaCpp, &config)?;

                runtime_acceleration =
                    runtime.acceleration().to_string();

                base_heartbeat.runtime_acceleration =
                    runtime_acceleration.clone();

                let base_url =
                    runtime.base_url().to_string();

                println!("LLAMA_RUNTIME_OWNERSHIP=managed");
                _managed_llama = Some(runtime);
                base_url
            }
        };

        let client = match _managed_llama.as_ref(){
            Some(runtime)=>ProductionLlamaClient::new_owned_v190(runtime)?,
            None=>ProductionLlamaClient::new(llama_base_url)?,
        };
        client.health_check()?;
        println!("LOCAL_RUNTIME_READY=true");
        Some(client)
    } else if control_session_v1.is_some() {
        println!("CONTROLLED_RUNTIME_START_DEFERRED=true");
        None
    } else {
        println!("NODE_CAPABILITY_MODE=deterministic_only");
        println!("NEURAL_RUNTIME_REQUIRED=false");
        None
    };

    let single_task_mode_v1 = env::var("EDGESWARM_SINGLE_TASK")
        .map(|value| value.trim() == "1")
        .unwrap_or(false);

    let mut operational_limit_v1 = 1_u16;

    if let Some(selected_model_v1) = active_selected_model.as_deref() {
        operational_limit_v1 = apply_active_model_heartbeat_v1(
            &mut base_heartbeat,
            &state,
            selected_model_v1,
        )?;

        base_heartbeat.runtime_acceleration =
            runtime_acceleration.clone();
    }

    if single_task_mode_v1 {
        operational_limit_v1 = 1;
        base_heartbeat.concurrency_limit = 1;
    }

    println!(
        "ACTIVE_EXECUTION_CERTIFIED_CONCURRENCY={}",
        operational_limit_v1
    );

    let http = Client::builder()
        .timeout(Duration::from_secs(65))
        .build()
        .map_err(|_| "backend_http_client_failed".to_string())?;

    #[cfg(target_os = "linux")]
    if control_session_v1.is_none(){
        crate::core::linux_update_v181::wait_for_activation_v181(
            &http,&auth_client,&mut auth,&base_heartbeat,&stop)?;
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let mut mac_pressure_192 = crate::core::mac_memory192::Monitor::new();
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let mut mac_held = control_session_v1.is_none()
        && mac_pressure_192.poll().held();
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let mac_held = false;
    let initial_heartbeat_v1=if control_session_v1.is_some() || mac_held {
        controlled_held_heartbeat_v1(&base_heartbeat)
    }else{base_heartbeat.clone()};
    let readiness_status = send_heartbeat(
        &http,
        &auth_client,
        &mut auth,
        &initial_heartbeat_v1,
    )?;

    println!("READINESS_HEARTBEAT_HTTP_STATUS={readiness_status}");

    if heartbeat_only {
        println!("HEARTBEAT_ONLY_MODE=true");
        println!("HEARTBEAT_SENT=true");
        println!("GET_JOBS_CALLED=false");
        println!("TASK_CLAIMED=false");
        println!("RESULT_SUBMITTED=false");
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    let mut next_linux_update_check_v181 = Instant::now();
    let mut last_idle_heartbeat = Instant::now();
    // Spread periodic network reads across devices, and do not restart a
    // runtime merely to refresh timestamps in its signed registry.
    let registry_jitter_v177 = hardware.as_bytes().iter()
        .fold(0_u64, |n, b| n + u64::from(*b)) % 60;
    let registry_interval_v177 = Duration::from_secs(300 + registry_jitter_v177);
    let mut next_registry_refresh_v177 = Instant::now() + registry_interval_v177;
    let mut idle192=Instant::now();
    let mut last_empty192=idle192;
    let mut next192=idle192+Duration::from_secs(900);
    let mut last_block_reason: Option<String> = None;

    // Claimed tasks discovered during correction redelivery are never
    // discarded. They remain dispatcher-owned until an execution slot
    // is available.
    let mut queued_claimed_tasks_v1: Vec<TaskEnvelope> = Vec::new();

    // SWARM_TRAINING_RUNTIME_ARTIFACT_POLL_V1
    // Separate from Company Model inference, gated off by default.
    let mut last_training_runtime_artifact_poll_v1 =
        Instant::now() - Duration::from_secs(900);
    let training_runtime_download_in_flight_v1 =
        Arc::new(AtomicBool::new(false));

    let mut last_hive_deployment_poll_v1 =
        Instant::now() - Duration::from_secs(120);
    let mut last_controlled_outbox_scan_v1=Instant::now()-Duration::from_secs(30);
    let mut controlled_outbox_cursor_v1=String::new();
    let mut last_control_report_revision_v1:Option<u64>=None;
    let mut next_control_start_v1=Instant::now();
    let mut next_auto_resume_v1=Instant::now();
    #[cfg(any(target_os="linux",windows))]
    let mut engine_recovery_suppressed_v190=false;
    #[cfg(any(target_os="linux",windows))]
    let mut next_engine_approval_v190=Instant::now();
    let maintenance_journal_v1=if control_session_v1.is_some(){
        Some(crate::core::idle_provisioning_v1::JournalStore::open(
            &crate::adapters::app_data_dir().join("node-maintenance-v1"),&hardware)?)
    }else{None};




    #[cfg(any(target_os="linux",windows))]
    macro_rules! withdraw_engine_v190 {
        () => {{
            engine_recovery_suppressed_v190=true;
            llama=None;
            if let Some(runtime)=_managed_llama.as_mut(){
                if let Err(error)=runtime.stop_verified_v1(){
                    let _=send_heartbeat(&http,&auth_client,&mut auth,
                        &controlled_held_heartbeat_v1(&base_heartbeat));
                    return Err(error);
                }
            }
            _managed_llama=None;
            state=NodeState::detect();
            base_heartbeat=ProductionHeartbeatV1::from_node_state(
                &state,env!("CARGO_PKG_VERSION"),"laptop",&[]);
            active_selected_model=base_heartbeat.model_id.clone();
            active_capability=base_heartbeat.model_capability.clone();
            active_runtime=base_heartbeat.runtime.clone();
            runtime_acceleration=base_heartbeat.runtime_acceleration.clone();
            poll_capabilities=base_heartbeat.capabilities.clone();
            operational_limit_v1=base_heartbeat.concurrency_limit;
            send_heartbeat(&http,&auth_client,&mut auth,
                &controlled_held_heartbeat_v1(&base_heartbeat))?;
            next_control_start_v1=Instant::now();
            next_registry_refresh_v177=Instant::now()+registry_interval_v177;
            println!("ENGINE_WITHDRAWN_LEGACY_START_PENDING=true");
        }}
    }

    loop {
        if stop.load(Ordering::Acquire)
            && queued_claimed_tasks_v1.is_empty()
        {
            println!("NODE_SERVICE_STOP_REQUESTED=true");
            println!("NODE_SERVICE_STOPPED=true");
            return Ok(());
        }

        // Preserve previously claimed tasks and correction affinity. Only a
        // drained ordinary dispatcher may send the no-capacity heartbeat.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if control_session_v1.is_none() && queued_claimed_tasks_v1.is_empty() {
            let hold = mac_pressure_192.poll().held();
            if hold != mac_held || (hold && last_idle_heartbeat.elapsed() >= Duration::from_secs(15)) {
                let snapshot = if hold {
                    controlled_held_heartbeat_v1(&base_heartbeat)
                } else {
                    base_heartbeat.clone()
                };
                send_heartbeat(&http, &auth_client, &mut auth, &snapshot)?;
                last_idle_heartbeat = Instant::now();
                mac_held = hold;
                println!("MACOS_RESOURCE_HOLD={hold}");
            }
            if hold {
                thread::sleep(Duration::from_millis(500));
                continue;
            }
        }

        // Idle dispatcher only: replay at most one encrypted exact signed
        // result, never start inference. Source activation remains locked.
        if crate::core::controlled_execution_v1::enabled()
            && !stop.load(Ordering::Acquire) && queued_claimed_tasks_v1.is_empty()
            && last_controlled_outbox_scan_v1.elapsed()>=Duration::from_secs(30)
            && crate::core::production_task_http::api_base()=="https://api.edgeswarm.io"{
            last_controlled_outbox_scan_v1=Instant::now();
            use crate::core::{controlled_result_outbox_v1::{recover_one,Recovery},
                controlled_attempt_transport_v1::AttemptTransport};
            let root=crate::adapters::app_data_dir().join("controlled-attempt-journal-v1");
            let replay=AttemptTransport::approved_https("https://api.edgeswarm.io/","api.edgeswarm.io")
                .and_then(|transport|recover_one(&root,&hardware,private_key.as_str(),
                    &auth,&transport,stop.as_ref(),&mut controlled_outbox_cursor_v1));
            match replay{
                Ok(Recovery::Idle)=>{},
                Ok(Recovery::AuthRefresh)=>{
                    if let Ok(next)=crate::core::production_task_http::refresh_auth(&auth_client,&auth.access_token){
                        if next.provider_email==auth.provider_email&&!next.access_token.is_empty(){auth=next;}
                    }
                }
                Ok(outcome)=>println!("CONTROLLED_OUTBOX_RECOVERY={outcome:?}"),
                Err(_)=>println!("CONTROLLED_OUTBOX_RECOVERY=review_required"),
            }
        }

        // MANAGED_LLAMA_EXIT_GUARD_V1
        if let Some(runtime_v1) = _managed_llama.as_mut() {
            let failure_v1 = match runtime_v1.observed_exit_v1() {
                Ok(None) => None,
                Ok(Some(status_v1)) => Some(format!("managed_llama_exited:{status_v1}")),
                Err(error_v1) => Some(error_v1),
            };
            if let Some(reason_v1) = failure_v1 {
                #[cfg(any(target_os="linux",windows))]
                if control_session_v1.is_some()
                    &&queued_claimed_tasks_v1.is_empty()
                    &&matches!(active_runtime.as_deref(),Some("zinc"|"gizinfer")){
                    println!("OWNED_ENGINE_EXITED={reason_v1}");
                    withdraw_engine_v190!();
                    continue;
                }
                println!("MANAGED_LLAMA_RUNTIME_UNAVAILABLE={reason_v1}");
                // MANAGED_LLAMA_CAPACITY_WITHDRAW_V1
                let mut unavailable_v1 = base_heartbeat.clone();
                unavailable_v1.status = "offline".into();
                unavailable_v1.model_status = "runtime_unavailable".into();
                unavailable_v1.model_id = None;
                unavailable_v1.model_capability = None;
                unavailable_v1.model_size_gb = None;
                unavailable_v1.capabilities.clear();
                unavailable_v1.eligible_model_capabilities.clear();
                unavailable_v1.current_task_ids.clear();

                if let Ok(client_v1) = Client::builder()
                    .timeout(Duration::from_secs(3))
                    .build()
                {
                    match send_heartbeat(
                        &client_v1,
                        &auth_client,
                        &mut auth,
                        &unavailable_v1,
                    ) {
                        Ok(_) => println!("RUNTIME_WITHDRAW_HEARTBEAT=PASS"),
                        Err(e) => println!("RUNTIME_WITHDRAW_HEARTBEAT_ERROR={e}"),
                    }
                }
                return Err(reason_v1);
            }
        }

        // CONTROLLED_IDLE_RUNTIME_LIFECYCLE_V1
        if let Some((client,store))=control_session_v1.as_ref(){
            use crate::core::node_control_v1::{self,Inputs,LocalIntent,Mode,Operation,Plan,Worker};
            use crate::core::idle_provisioning_v1::{Record,Stage};
            if queued_claimed_tasks_v1.is_empty(){
                let running=controlled_local_running_v1(&stop);
                let intent=if running {LocalIntent::Running}else{LocalIntent::UserStopped};
                let wallet=public_wallet.wallet_address.to_ascii_lowercase();
                let fresh=client.poll(store,&wallet,private_key.as_str(),
                    &auth.access_token,intent).ok();
                let journal_store=maintenance_journal_v1.as_ref()
                    .ok_or("maintenance_journal_missing")?;
                let mut durable=journal_store.latest()?;
                if let (Some(r),Some(f))=(durable.as_ref(),fresh.as_ref()){
                    if r.incomplete() && f.snapshot.revision>=r.revision
                        && f.snapshot.mode!=Mode::Active{
                        journal_store.append(r.with_stage(Stage::Failed))?;
                        durable=journal_store.latest()?;
                        last_control_report_revision_v1=None;
                        println!("INTERRUPTED_MAINTENANCE=FAILED");
                    }
                }
                let policy_journal=durable.as_ref().map(Record::policy_journal);
                let current_record=durable.as_ref().filter(|r|
                    fresh.as_ref().is_some_and(|f|r.matches_command(&f.snapshot)));
                let plan=node_control_v1::decide(Inputs{
                    hardware_id:&hardware,local_intent:intent,
                    verified_snapshot:fresh.as_ref().map(|f|&f.snapshot),
                    control_fresh:fresh.as_ref().is_some_and(|f|f.fresh()),
                    maintenance_granted:fresh.as_ref().is_some_and(|f|f.maintenance_granted()),
                    worker:if _managed_llama.is_some()&&llama.is_some(){
                        Worker::ApprovedReady
                    }else{Worker::Stopped},
                    active_attempts:0,journal:policy_journal.as_ref(),
                });

                if plan==Plan::BeginMaintenance(Operation::RefreshModels)
                    && active_company_runtime_v1.is_none()
                    && !training_runtime_download_in_flight_v1.load(Ordering::Acquire)
                    && Instant::now()>=next_control_start_v1{
                    next_control_start_v1=Instant::now()+Duration::from_secs(30);
                    let result=(||->Result<ControlledRefreshActivationV1,String>{
                        let current=active_selected_model.as_deref()
                            .ok_or("idle_existing_certified_model_required")?;
                        let expected=fresh.as_ref().ok_or("idle_snapshot_missing")?
                            .snapshot.clone();
                        let mut maintenance=ControlledModelMaintenanceV1{
                            client,store,auth_client:&auth_client,auth:&mut auth,
                            wallet:&wallet,key:private_key.as_str(),stop:&stop,
                            expected,held:controlled_held_heartbeat_v1(&base_heartbeat),
                            http:Client::builder().no_proxy()
                                .redirect(reqwest::redirect::Policy::none())
                                .timeout(Duration::from_secs(8)).build()
                                .map_err(|_|"idle_maintenance_http_client_failed")?,
                        };
                        execute_controlled_model_refresh_v1(
                            &mut maintenance,journal_store,&state,current,
                            &mut _managed_llama,&mut llama,single_task_mode_v1)
                    })();
                    match result{
                        Ok(activated)=>{
                            state=activated.state;
                            active_selected_model=Some(activated.selected);
                            runtime_acceleration=activated.acceleration;
                            operational_limit_v1=activated.limit;
                            active_capability=activated.heartbeat.model_capability.clone();
                            active_runtime=activated.heartbeat.runtime.clone();
                            poll_capabilities=activated.heartbeat.capabilities.clone();
                            base_heartbeat=activated.heartbeat;
                            _managed_llama=Some(activated.runtime);
                            llama=Some(activated.local);
                            #[cfg(any(target_os="linux",windows))]
                            {engine_recovery_suppressed_v190=false;}
                            println!("SIGNED_MODEL_REFRESH=PASS");
                        }
                        Err(_)=>println!("SIGNED_MODEL_REFRESH=DEFERRED_OR_FAILED"),
                    }
                    last_control_report_revision_v1=None;
                    continue;
                }

                let restart=plan==Plan::BeginMaintenance(Operation::RestartWorker)
                    && active_company_runtime_v1.is_none()
                    && !training_runtime_download_in_flight_v1.load(Ordering::Acquire);
                let recover_completed=plan==Plan::AwaitVerifiedResume
                    && _managed_llama.is_none()
                    && current_record.is_some_and(|r|r.stage==Stage::Activated
                        && matches!(r.operation,Operation::RestartWorker|Operation::RefreshModels))
                    && fresh.as_ref().is_some_and(|f|f.maintenance_granted());
                if (plan==Plan::StartApprovedWorker||restart||recover_completed)
                    && Instant::now()>=next_control_start_v1 {
                    next_control_start_v1=Instant::now()+Duration::from_secs(30);
                    let result=(||->Result<(),String>{
                        let mut selected=if recover_completed{
                            Some(current_record.ok_or("maintenance_record_missing")?.target_model.clone())
                        }else{active_selected_model.clone()};
                        let previous=crate::core::signed_model_registry::active_or_cached_model_registry_v171()
                            .ok_or("controlled_registry_missing")?;
                        let registry=crate::core::signed_model_registry::fetch_signed_model_registry_v171()?;
                        if registry.payload.issued_at_unix<previous.payload.issued_at_unix
                            || !compatible_runtime_registry_v190(&previous,&registry,&state.models){
                            return Err("controlled_registry_recertification_required".into());
                        }
                        #[cfg(any(target_os="linux",windows))]
                        if !restart&&!recover_completed&&!engine_recovery_suppressed_v190{
                            if let Some(r)=durable.as_ref().filter(|r|
                                r.stage==Stage::Activated
                                &&engine_v190::profile(&registry,&r.target_model).is_some()){
                                selected=Some(r.target_model.clone());
                            }
                        }
                        let selected=selected.ok_or("controlled_certified_model_missing")?;
                        #[cfg(any(target_os="linux",windows))]
                        if engine_v190::profile(&registry,&selected).is_some(){
                            let expected=fresh.as_ref().ok_or("control_snapshot_missing")?
                                .snapshot.clone();
                            let mut m=ControlledModelMaintenanceV1{
                                client,store,auth_client:&auth_client,auth:&mut auth,
                                wallet:&wallet,key:private_key.as_str(),stop:&stop,
                                expected:expected.clone(),
                                held:controlled_held_heartbeat_v1(&base_heartbeat),
                                http:Client::builder().no_proxy()
                                    .redirect(reqwest::redirect::Policy::none())
                                    .timeout(Duration::from_secs(8)).build()
                                    .map_err(|_|"engine_recovery_http_failed")?,
                            };
                            let activated=engine_v190::recover(
                                &mut m,journal_store,&state,&registry,&selected,
                                durable.as_ref(),restart,recover_completed,
                                &mut _managed_llama,&mut llama)?;
                            drop(m);
                            if !restart&&!recover_completed{
                                let after=client.poll(store,&wallet,private_key.as_str(),
                                    &auth.access_token,LocalIntent::Running)?;
                                if after.snapshot!=expected||!after.fresh()
                                    ||!controlled_local_running_v1(&stop){
                                    return Err("engine_recovery_authority_changed".into());
                                }
                                send_heartbeat(&http,&auth_client,&mut auth,&activated.heartbeat)?;
                            }
                            state=activated.state;
                            active_selected_model=Some(activated.selected);
                            runtime_acceleration=activated.acceleration;
                            operational_limit_v1=activated.limit;
                            active_capability=activated.heartbeat.model_capability.clone();
                            active_runtime=activated.heartbeat.runtime.clone();
                            poll_capabilities=activated.heartbeat.capabilities.clone();
                            base_heartbeat=activated.heartbeat;
                            _managed_llama=Some(activated.runtime);
                            llama=Some(activated.local);
                            active_company_runtime_v1=None;
                            return Ok(());
                        }
                        crate::core::signed_model_registry::install_verified_model_registry_v171(registry);
                        let next_state=NodeState::detect();
                        let (config,acceleration)=verified_idle_runtime_config_v177(&next_state,&selected)?;
                        let slots=certified_concurrency_for_model_v1(&next_state,&selected);
                        let expected=&fresh.as_ref().ok_or("control_snapshot_missing")?.snapshot;
                        let refresh_recovery=recover_completed
                            && current_record.is_some_and(|r|r.operation==Operation::RefreshModels);
                        if refresh_recovery{
                            let registry=crate::core::signed_model_registry::active_or_cached_model_registry_v171()
                                .ok_or("idle_recovery_registry_missing")?;
                            if !registry.payload.models.iter().any(|d|d.selected_model==selected
                                && crate::core::model_provisioning::idle_text_definition_allowed_v1(
                                    d,&registry,next_state.hardware.total_memory_bytes)){
                                return Err("idle_recovery_model_no_longer_approved".into());
                            }
                        }
                        let identity=if restart||recover_completed{
                            Some(controlled_restart_identity_v1(&config,&selected,&acceleration,
                                if refresh_recovery{0}else{slots})?)
                        }else{None};
                        if restart||recover_completed{
                            send_heartbeat(&http,&auth_client,&mut auth,
                                &controlled_held_heartbeat_v1(&base_heartbeat))?;
                        }
                        let before=client.poll(store,&wallet,private_key.as_str(),
                            &auth.access_token,LocalIntent::Running)?;
                        if &before.snapshot!=expected || !before.fresh()
                            || !controlled_local_running_v1(&stop){
                            return Err("control_changed_before_runtime_start".into());
                        }
                        let mut command_record:Option<Record>=None;
                        if restart||recover_completed{
                            if !before.maintenance_granted(){
                                return Err("maintenance_grant_required".into());
                            }
                            let identity=identity.ok_or("maintenance_identity_missing")?;
                            if recover_completed{
                                if current_record.map(|r|r.target_identity.as_str())!=Some(identity.as_str()){
                                    return Err("maintenance_recovery_identity_changed".into());
                                }
                            }else{
                                let record=Record{
                                    hardware_id:hardware.clone(),
                                    revision:before.snapshot.revision,
                                    command_id:before.snapshot.command_id.clone().ok_or("command_id_missing")?,
                                    target_model:selected.clone(),operation:Operation::RestartWorker,
                                    target_identity:identity.clone(),
                                    prior_identity:if _managed_llama.is_some(){Some(identity)}else{None},
                                    activation_identity:None,
        stage:Stage::Started,
                                };
                                let model=base_heartbeat.model_id.as_deref().ok_or("maintenance_model_missing")?;
                                let sha=base_heartbeat.metadata.runtime_sha256.as_deref()
                                    .ok_or("maintenance_release_missing")?;
                                journal_store.append(record.clone())?;
                                client.report(store,&before,&wallet,private_key.as_str(),
                                    &auth.access_token,LocalIntent::Running,"started",model,sha)?;
                                journal_store.append(record.with_stage(Stage::Verified))?;
                                journal_store.append(record.with_stage(Stage::Certified))?;
                                if !before.fresh()||!controlled_local_running_v1(&stop){
                                    return Err("maintenance_permission_expired".into());
                                }
                                llama=None;
                                if let Some(runtime)=_managed_llama.as_mut(){
                                    runtime.stop_verified_v1()?;
                                }
                                _managed_llama=None;
                                command_record=Some(record);
                            }
                        }
                        let (runtime,local)=start_certified_controlled_runtime_v1(
                            &next_state,&selected,&config,&acceleration,slots,
                            ||if controlled_local_running_v1(&stop){Ok(())}
                                else{Err("controlled_runtime_local_stop".into())})?;
                        let mut heartbeat=ProductionHeartbeatV1::from_node_state(
                            &next_state,env!("CARGO_PKG_VERSION"),"laptop",&[]);
                        let mut limit=apply_active_model_heartbeat_v1(&mut heartbeat,&next_state,&selected)?;
                        if single_task_mode_v1 {limit=1;}
                        heartbeat.concurrency_limit=limit;
                        heartbeat.runtime_acceleration=acceleration.clone();
                        #[cfg(target_os="linux")]
                        crate::core::linux_update_v181::wait_for_activation_v181(
                            &http,&auth_client,&mut auth,&heartbeat,&stop)?;
                        if restart||recover_completed{
                            send_heartbeat(&http,&auth_client,&mut auth,
                                &controlled_held_heartbeat_v1(&base_heartbeat))?;
                        }
                        let after=client.poll(store,&wallet,private_key.as_str(),
                            &auth.access_token,LocalIntent::Running)?;
                        if &after.snapshot!=expected || !after.fresh()
                            || !controlled_local_running_v1(&stop){
                            return Err("control_changed_during_runtime_start".into());
                        }
                        if restart||recover_completed{
                            if !after.maintenance_granted(){
                                return Err("maintenance_grant_changed".into());
                            }
                            let activation_identity=controlled_activated_identity_v1(
                                &next_state,&selected,&config,&acceleration,slots,
                                runtime.base_url())?;
                            if recover_completed && current_record
                                .and_then(|r|r.activation_identity.as_deref())
                                !=Some(activation_identity.as_str()){
                                return Err("maintenance_activated_profile_changed".into());
                            }
                            if let Some(record)=command_record.as_ref(){
                                journal_store.append(record.activated(activation_identity))?;
                            }
                        }else{
                            send_heartbeat(&http,&auth_client,&mut auth,&heartbeat)?;
                        }
                        active_selected_model=Some(selected);
                        state=next_state;
                        runtime_acceleration=acceleration;
                        operational_limit_v1=limit;
                        active_capability=heartbeat.model_capability.clone();
                        active_runtime=heartbeat.runtime.clone();
                        poll_capabilities=heartbeat.capabilities.clone();
                        base_heartbeat=heartbeat;
                        _managed_llama=Some(runtime);
                        llama=Some(local);
                        active_company_runtime_v1=None;
                        Ok(())
                    })();
                    match result{
                        Ok(())=>{
                            println!("CONTROLLED_RUNTIME_RECOVERY=PASS");
                            last_idle_heartbeat=Instant::now();
                            last_control_report_revision_v1=None;
                            continue;
                        }
                        Err(_)=>{
                            println!("CONTROLLED_RUNTIME_RECOVERY=DEFERRED");
                            #[cfg(any(target_os="linux",windows))]
                            if plan==Plan::StartApprovedWorker
                                &&!engine_recovery_suppressed_v190
                                &&(matches!(active_runtime.as_deref(),Some("zinc"|"gizinfer"))
                                    ||durable.as_ref().is_some_and(|r|
                                        r.stage==Stage::Activated)){
                                engine_recovery_suppressed_v190=true;
                                llama=None;
                                if let Some(runtime)=_managed_llama.as_mut(){
                                    runtime.stop_verified_v1()?;
                                }
                                _managed_llama=None;
                                state=NodeState::detect();
                                base_heartbeat=ProductionHeartbeatV1::from_node_state(
                                    &state,env!("CARGO_PKG_VERSION"),"laptop",&[]);
                                active_selected_model=base_heartbeat.model_id.clone();
                                active_capability=base_heartbeat.model_capability.clone();
                                active_runtime=base_heartbeat.runtime.clone();
                                runtime_acceleration=base_heartbeat.runtime_acceleration.clone();
                                poll_capabilities=base_heartbeat.capabilities.clone();
                                operational_limit_v1=base_heartbeat.concurrency_limit;
                                send_heartbeat(&http,&auth_client,&mut auth,
                                    &controlled_held_heartbeat_v1(&base_heartbeat))?;
                                next_control_start_v1=Instant::now();
                                println!("ENGINE_RECOVERY_FALLBACK_PENDING=true");
                                continue;
                            }
                            if restart||recover_completed{
                                last_control_report_revision_v1=None;
                                continue;
                            }
                        },
                    }
                }

                #[cfg(any(target_os="linux",windows))]
                if plan.allows_new_work()
                    &&matches!(active_runtime.as_deref(),Some("zinc"|"gizinfer")){
                    let refresh=Instant::now()>=next_engine_approval_v190;
                    let result=engine_v190::require_active_approval(
                        &state,active_selected_model.as_deref().unwrap_or(""),
                        durable.as_ref(),refresh);
                    if refresh{
                        next_engine_approval_v190=Instant::now()+Duration::from_secs(60);
                    }
                    if let Err(error)=result{
                        println!("ENGINE_APPROVAL_WITHDRAWN={error}");
                        withdraw_engine_v190!();
                        continue;
                    }
                }

                if plan.allows_new_work() && controlled_local_running_v1(&stop)
                    && fresh.as_ref().is_some_and(|f|f.fresh()){
                    last_control_report_revision_v1=None;
                }else{
                    let was_owned=_managed_llama.is_some();
                    let completed=current_record.is_some_and(|r|r.stage==Stage::Activated
                        && r.activation_identity.is_some()
                        && active_selected_model.as_deref()==Some(r.target_model.as_str()));
                    let failed=current_record.is_some_and(|r|
                        matches!(r.stage,Stage::Failed|Stage::RolledBack));
                    let no_operation=fresh.as_ref().is_some_and(|f|
                        f.snapshot.operation==Operation::None);
                    let warm=!failed && plan==Plan::AwaitVerifiedResume
                        && completed
                        && fresh.as_ref().is_some_and(|f|f.fresh())
                        && controlled_local_running_v1(&stop)
                        && _managed_llama.is_some()
                        && llama.as_ref().is_some_and(|c|c.health_check().is_ok());
                    if !warm{
                        llama=None;
                        if let Some(runtime)=_managed_llama.as_mut(){
                            runtime.stop_verified_v1()?;
                        }
                        _managed_llama=None;
                        active_company_runtime_v1=None;
                    }
                    let revision=fresh.as_ref().map(|f|f.snapshot.revision);
                    if (was_owned&&!warm) || revision!=last_control_report_revision_v1
                        || last_idle_heartbeat.elapsed()>=Duration::from_secs(10){
                        let heartbeat=if warm{base_heartbeat.clone()}
                            else{controlled_held_heartbeat_v1(&base_heartbeat)};
                        last_idle_heartbeat=Instant::now();
                        last_control_report_revision_v1=revision;
                        if send_heartbeat(&http,&auth_client,&mut auth,&heartbeat).is_ok(){
                            if let (Some(f),Some(model),Some(sha))=(fresh.as_ref(),
                                heartbeat.model_id.as_deref(),heartbeat.metadata.runtime_sha256.as_deref()){
                                let outcome=if failed{Some("failed")}
                                    else if completed&&warm{Some("succeeded")}
                                    else if completed{None}
                                    else if warm&&no_operation{Some("ready")}
                                    else{Some("received")};
                                if let Some(outcome)=outcome{
                                    if client.report(store,f,&wallet,private_key.as_str(),
                                        &auth.access_token,intent,outcome,model,sha).is_ok(){
                                        println!("CONTROL_REPORT_ACK={outcome}");
                                        if outcome=="succeeded"
                                            && completed&&warm
                                            && f.snapshot.operation==Operation::RefreshModels
                                            && Instant::now()>=next_auto_resume_v1
                                            && controlled_local_running_v1(&stop){
                                            next_auto_resume_v1=Instant::now()+Duration::from_secs(30);
                                            match client.request_auto_provision_v1(
                                                store,f,&wallet,private_key.as_str(),
                                                &auth.access_token,"resume"){
                                                Ok(())=>println!("AUTO_MODEL_RESUME_REQUESTED=true"),
                                                Err(error)=>println!("AUTO_MODEL_RESUME_HELD={error}"),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !controlled_local_running_v1(&stop){return Ok(());}
                    thread::sleep(Duration::from_secs(2));
                    continue;
                }
            }
        }

        if control_session_v1.is_none() && crate::core::capacity_test_control::
            capacity_test_request_pending_v1()
        {
            if !queued_claimed_tasks_v1.is_empty() {
                println!(
                    "CAPACITY_TEST_REQUEST_DEFERRED=claimed_queue"
                );
            } else {
                match crate::core::capacity_test_control::
                    take_capacity_test_request_v1()
                {
                    Ok(true) => {
                        println!(
                            "CAPACITY_TEST_REQUEST_CONSUMED=true"
                        );

                        run_capacity_test_at_idle_v1(
                            &mut state,
                            &active_selected_model,
                            &mut runtime_acceleration,
                            &mut base_heartbeat,
                            &mut _managed_llama,
                            &mut llama,
                            &mut operational_limit_v1,
                            single_task_mode_v1,
                        )?;

                        // Capacity test restores an unadapted llama runtime.
                        active_company_runtime_v1 = None;

                        let status_v1 = send_heartbeat(
                            &http,
                            &auth_client,
                            &mut auth,
                            &base_heartbeat,
                        )?;

                        println!(
                            "CAPACITY_TEST_POST_HEARTBEAT_HTTP_STATUS={status_v1}"
                        );

                        last_idle_heartbeat =
                            Instant::now();

                        continue;
                    }

                    Ok(false) => {}

                    Err(error_v1) => {
                        crate::core::certification_progress::
                            certification_error_v1(
                                error_v1.clone()
                            );

                        println!(
                            "CAPACITY_TEST_REQUEST_ERROR={error_v1}"
                        );
                    }
                }
            }
        }

        // HIVE_DEPLOYMENT_POLL_INTEGRATION_V1
        // Deployment only: do not advertise or claim Company Model
        // inference until dispatcher isolation is validated.
        if control_session_v1.is_none() && queued_claimed_tasks_v1.is_empty()
            && !stop.load(Ordering::Acquire)
            && crate::core::company_model_http::
                company_model_node_enabled_v1()
            && last_hive_deployment_poll_v1.elapsed()
                >= Duration::from_secs(60)
        {
            match crate::core::company_model_http::
                fetch_company_deployment_v1(
                    &http,
                    &auth_client,
                    &mut auth,
                    &hardware,
                )
            {
                Ok(Some(deployment_v1)) => {
                    match crate::core::company_model_http::
                        provision_company_deployment_v1(
                            &http,
                            &deployment_v1,
                        )
                    {
                        Ok(()) => {
                            println!(
                                "HIVE_DEPLOYMENT_STAGED_VERSION={}",
                                deployment_v1.version
                            );
                            // HIVE_DEPLOYMENT_CAPABILITY_REFRESH_V1
                            // Refresh only capability + Company Model metadata;
                            // retain the actively selected base model heartbeat.
                            let refreshed_hive_v1 =
                                ProductionHeartbeatV1::from_node_state(
                                    &state,
                                    env!("CARGO_PKG_VERSION"),
                                    "laptop",
                                    &[],
                                );
                            base_heartbeat.capabilities = refreshed_hive_v1.capabilities;
                            base_heartbeat.metadata.company_model_v1 =
                                refreshed_hive_v1.metadata.company_model_v1;
                            poll_capabilities = base_heartbeat.capabilities.clone();

                            match send_heartbeat(
                                &http,
                                &auth_client,
                                &mut auth,
                                &base_heartbeat,
                            ) {
                                Ok(status_v1) => println!(
                                    "HIVE_DEPLOYMENT_HEARTBEAT_HTTP_STATUS={status_v1}"
                                ),
                                Err(error_v1) => println!(
                                    "HIVE_DEPLOYMENT_HEARTBEAT_ERROR={error_v1}"
                                ),
                            }
                        }

                        Err(error_v1) => {
                            println!(
                                "HIVE_DEPLOYMENT_PROVISION_ERROR={error_v1}"
                            );
                        }
                    }
                }

                Ok(None) => {}

                Err(error_v1) => {
                    println!(
                        "HIVE_DEPLOYMENT_POLL_ERROR={error_v1}"
                    );
                }
            }

            last_hive_deployment_poll_v1 = Instant::now();
        }
        // TRAINING_RUNTIME_AUTO_PROVISION_CANDIDATE_V1
        // Download runs on a background thread so inference polling remains
        // responsive. No executable is started or training capability added.
        if control_session_v1.is_none() && queued_claimed_tasks_v1.is_empty()
            && !stop.load(Ordering::Acquire)
            && last_training_runtime_artifact_poll_v1.elapsed()
                >= Duration::from_secs(900)
            && crate::core::training_runtime_provisioning_v1::
                automatic_provisioning_enabled_v1()
            && !training_runtime_download_in_flight_v1.swap(
                true,
                Ordering::AcqRel,
            )
        {
            last_training_runtime_artifact_poll_v1 = Instant::now();
            let training_state_v1 = state.clone();
            let training_hardware_v1 = hardware.clone();
            let training_in_flight_v1 =
                training_runtime_download_in_flight_v1.clone();
            thread::spawn(move || {
                let outcome_v1 = std::panic::catch_unwind(
                    std::panic::AssertUnwindSafe(|| {
                        (|| -> Result<Option<String>, String> {
                            let client_v1 = SupabaseAuthClient::from_env()?;
                            let mut auth_v1 = read_auth()?;
                            crate::core::training_runtime_provisioning_v1::
                                poll_and_stage_candidate_v1(
                                    &training_state_v1,
                                    &training_hardware_v1,
                                    &client_v1,
                                    &mut auth_v1,
                                )
                        })()
                    }),
                );
                // Always release this in-process guard, including panics.
                training_in_flight_v1.store(false, Ordering::Release);
                match outcome_v1 {
                    Ok(Ok(Some(hash_v1))) => println!(
                        "TRAINING_RUNTIME_INACTIVE_CANDIDATE_STAGED_SHA256={hash_v1}"
                    ),
                    Ok(Ok(None)) => {},
                    Ok(Err(error_v1)) => println!(
                        "TRAINING_RUNTIME_PROVISION_SKIPPED_OR_FAILED={error_v1}"
                    ),
                    Err(_) => println!(
                        "TRAINING_RUNTIME_PROVISION_WORKER_PANICKED=true"
                    ),
                }
            });
        }

        let tasks_v1 = if !queued_claimed_tasks_v1.is_empty() {
            let take_v1 = usize::min(
                usize::from(operational_limit_v1),
                queued_claimed_tasks_v1.len(),
            );

            queued_claimed_tasks_v1
                .drain(0..take_v1)
                .collect::<Vec<_>>()
        } else {
            // Fresh polls only. Never repartition or discard already claimed tasks.
            let request_limit_192 = operational_limit_v1;
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let request_limit_192 = {
                let allowed = mac_pressure_192.poll().slots(operational_limit_v1);
                if allowed == 0 {
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
                allowed.min(request_limit_192)
            };
            let poll_v1 = match poll_once_with_limit_worker_v1(
                &http,
                &auth_client,
                &mut auth,
                &hardware,
                &poll_capabilities,
                request_limit_192,
            ) {
                Ok(poll_v1) => poll_v1,

                Err(error_v1)
                    if transient_node_transport_error_v1(&error_v1) =>
                {
                    println!("POLL_TRANSIENT_ERROR={error_v1}");
                    println!("POLL_RETRYING=true");

                    for _ in 0..20 {
                        if stop.load(Ordering::Acquire) {
                            println!(
                                "NODE_SERVICE_STOP_REQUESTED=true"
                            );
                            println!("NODE_SERVICE_STOPPED=true");
                            return Ok(());
                        }

                        thread::sleep(Duration::from_millis(100));
                    }

                    continue;
                }

                Err(error_v1) => return Err(error_v1),
            };

            if poll_v1.blocked {
                let reason_v1 = poll_v1
                    .block_reason
                    .as_deref()
                    .unwrap_or("unspecified")
                    .to_string();

                if last_block_reason.as_deref()
                    != Some(reason_v1.as_str())
                {
                    println!("TASK_CLAIMED=false");
                    println!("POLL_BLOCKED=true");
                    println!("POLL_BLOCK_REASON={reason_v1}");
                    println!(
                        "POLL_BLOCK_MESSAGE={}",
                        poll_v1.message.as_deref().unwrap_or("")
                    );
                    println!(
                        "NODE_WAITING_FOR_ASSIGNMENT_APPROVAL=true"
                    );

                    last_block_reason = Some(reason_v1);
                }

                if last_idle_heartbeat.elapsed()
                    >= Duration::from_secs(15)
                {
                    let status_v1 = send_heartbeat(
                        &http,
                        &auth_client,
                        &mut auth,
                        &base_heartbeat,
                    )?;

                    println!(
                        "IDLE_HEARTBEAT_HTTP_STATUS={status_v1}"
                    );

                    last_idle_heartbeat = Instant::now();
                }

                thread::sleep(Duration::from_millis(500));
                continue;
            }

            if last_block_reason.take().is_some() {
                println!("POLL_BLOCKED=false");
                println!(
                    "NODE_WAITING_FOR_ASSIGNMENT_APPROVAL=false"
                );
                println!(
                    "POLL_ASSIGNMENT_ELIGIBILITY_RESTORED=true"
                );
            }

            tasks_from_poll_v1(poll_v1)
        };

        if !tasks_v1.is_empty(){idle192=Instant::now();}
        if tasks_v1.is_empty() {
            // Quiescent in the normal poll loop. Never run this path inside a
            // controlled session, a resident pool, training or company work.
            if control_session_v1.is_none() && rebalance192::enabled()
                && queued_claimed_tasks_v1.is_empty() && active_company_runtime_v1.is_none()
                && !single_task_mode_v1 && !stop.load(Ordering::Acquire)
                && _managed_llama.is_some() && llama.is_some() && active_runtime.as_deref()==Some("llama.cpp")
                && !training_runtime_download_in_flight_v1.load(Ordering::Acquire)
                && controlled_local_running_v1(&stop)
            {
                let t=Instant::now();
                if t.duration_since(last_empty192)>Duration::from_secs(60){idle192=t;}
                last_empty192=t;
                if t.duration_since(idle192)>=Duration::from_secs(900) && t>=next192 {
                    next192=t+registry_interval_v177;
                    if let Some(prior)=active_selected_model.clone(){
                        base_heartbeat.refresh_update_lifecycle_v1();
                        if base_heartbeat.status=="online" {
                            send_heartbeat(&http,&auth_client,&mut auth,&base_heartbeat)?;
                            match rebalance192::request(&auth,&state,&public_wallet.wallet_address,
                                                        &prior,idle192.elapsed().as_secs()){
                                Ok(None)=>{},
                                Err(_)=>{
                                    // A lost withdrawal reply never authorizes switching.
                                    send_heartbeat(&http,&auth_client,&mut auth,&base_heartbeat)?;
                                    println!("MODEL_SWITCH_192=DEFERRED");
                                }
                                Ok(Some(reply))=>{
                                    let a=rebalance192::switch(&state,&prior,&reply,&stop,
                                                               &mut _managed_llama,&mut llama)?;
                                    state=a.state;
                                    base_heartbeat=a.heartbeat;
                                    operational_limit_v1=a.limit;
                                    active_capability=base_heartbeat.model_capability.clone();
                                    active_runtime=base_heartbeat.runtime.clone();
                                    runtime_acceleration=a.acceleration;
                                    active_selected_model=Some(a.selected.clone());
                                    _managed_llama=Some(a.runtime);
                                    llama=Some(a.local);
                                    poll_capabilities=base_heartbeat.capabilities.clone();
                                    #[cfg(any(target_os="windows",target_os="macos"))]
                                    note_retirement_activation_v177(&a.selected,&mut retirement_bookkeeping_ok_v177);
                                    if !controlled_local_running_v1(&stop){return Ok(())}
                                    send_heartbeat(&http,&auth_client,&mut auth,&base_heartbeat)?;
                                    println!("MODEL_SWITCH_192_READY={}",a.selected);
                                    idle192=Instant::now();
                                    last_idle_heartbeat=idle192;
                                    continue;
                                }
                            }
                            last_idle_heartbeat=Instant::now();
                        }
                    }
                }
            }else{idle192=Instant::now();}

            if let Some((client,store))=control_session_v1.as_ref(){
                if Instant::now()>=next_registry_refresh_v177
                    && queued_claimed_tasks_v1.is_empty()
                    && !single_task_mode_v1 && _managed_llama.is_some()
                    && active_company_runtime_v1.is_none()
                    && !training_runtime_download_in_flight_v1.load(Ordering::Acquire)
                    && controlled_local_running_v1(&stop){
                    next_registry_refresh_v177=Instant::now()+registry_interval_v177;
                    let result=(||->Result<bool,String>{
                        let current=active_selected_model.as_deref()
                            .ok_or("periodic_active_model_missing")?;
                        if !controlled_periodic_model_upgrade_v1(&state,current)?{
                            return Ok(false);
                        }
                        if !controlled_local_running_v1(&stop)
                            ||!controlled_refresh_dispatch_auth_v1(&mut auth){
                            return Err("periodic_local_intent_changed".into());
                        }
                        send_heartbeat(&http,&auth_client,&mut auth,&base_heartbeat)?;
                        let wallet=public_wallet.wallet_address.to_ascii_lowercase();
                        let fresh=client.poll(store,&wallet,private_key.as_str(),
                            &auth.access_token,crate::core::node_control_v1::LocalIntent::Running)?;
                        if !controlled_local_running_v1(&stop){
                            return Err("periodic_local_stop".into());
                        }
                        client.request_auto_provision_v1(store,&fresh,&wallet,
                            private_key.as_str(),&auth.access_token,"refresh")?;
                        Ok(true)
                    })();
                    match result{
                        Ok(true)=>{println!("AUTO_MODEL_REFRESH_REQUESTED=true");continue;}
                        Ok(false)=>println!("AUTO_MODEL_UPGRADE_AVAILABLE=false"),
                        Err(error)=>{println!("AUTO_MODEL_REFRESH_DEFERRED={error}");continue;}
                    }
                }
            }

            #[cfg(target_os = "linux")]
            if control_session_v1.is_none() && Instant::now() >= next_linux_update_check_v181
                && queued_claimed_tasks_v1.is_empty()
                && !stop.load(Ordering::Acquire)
                && !training_runtime_download_in_flight_v1.load(Ordering::Acquire)
            {
                next_linux_update_check_v181 = Instant::now() + Duration::from_secs(5);
                match crate::core::linux_update_v181::maybe_drain_v181(
                    &http, &auth_client, &mut auth, &hardware,
                    &public_wallet.wallet_address, &base_heartbeat,
                ) {
                    Ok(Some(nonce)) => {
                        println!("LINUX_UPDATE_DRAIN_GRANTED={nonce}");
                        return Ok(());
                    }
                    Ok(None) => {}
                    Err(error) => {
                        println!("LINUX_UPDATE_DRAIN_DEFERRED={error}");
                        // A lost permit response may have withdrawn the node.
                        // Do not poll again until healthy readiness is restored.
                        send_heartbeat(&http, &auth_client, &mut auth, &base_heartbeat)?;
                        last_idle_heartbeat = Instant::now();
                    }
                }
            }
            // A successful empty dispatch response and an empty local queue
            // establish local quiescence. W10's device lock separately checks
            // reserved work that has not yet reached this worker.
            if control_session_v1.is_none() && Instant::now() >= next_registry_refresh_v177
                && queued_claimed_tasks_v1.is_empty()
                && !stop.load(Ordering::Acquire)
                && !single_task_mode_v1
                && _managed_llama.is_some()
                && active_company_runtime_v1.is_none()
                && !training_runtime_download_in_flight_v1.load(Ordering::Acquire)
            {
                next_registry_refresh_v177 = Instant::now() + registry_interval_v177;
                if let Some(previous) = active_selected_model.clone() {
                    match prepare_idle_model_migration_v177(&state, &previous) {
                        Ok((Some(plan), _fresh)) => {
                            base_heartbeat.refresh_update_lifecycle_v1();
                            if base_heartbeat.status == "online" && !stop.load(Ordering::Acquire) {
                                // Refresh readiness immediately before asking for the
                                // atomic withdrawal. A denied grant leaves the old model live.
                                let permit = send_heartbeat(&http, &auth_client, &mut auth, &base_heartbeat)
                                    .and_then(|_| crate::core::production_task_http::
                                        begin_idle_model_migration_v1(&http, &auth_client, &mut auth,
                                            &hardware, &public_wallet.wallet_address, &previous, &plan.target));
                                match permit {
                                    Ok(true) => {
                                        println!("MODEL_MIGRATION_ASSIGNMENT_WITHDRAWN=true");
                                        if stop.load(Ordering::Acquire) {
                                            return Ok(());
                                        }
                                        #[cfg(any(target_os = "windows", target_os = "macos"))]
                                        note_retirement_activation_v177(&plan.target, &mut retirement_bookkeeping_ok_v177);
                                        // Drop only the managed local runtime, not provider
                                        // credentials, desired state, or installed artifacts.
                                        llama = None;
                                        _managed_llama = None;
                                        let target_limit = certified_concurrency_for_model_v1(&state, &plan.target);
                                        let (runtime, client, actual_model) = match start_checked_idle_runtime_v177(
                                            &plan.target_config, &plan.target_acceleration, target_limit) {
                                            Ok((runtime, client)) => {
                                                println!("MODEL_MIGRATION_ACTIVATED={}", plan.target);
                                                (runtime, client, plan.target)
                                            }
                                            Err(error) => {
                                                println!("MODEL_MIGRATION_TARGET_FAILED={error}");
                                                #[cfg(any(target_os = "windows", target_os = "macos"))]
                                                note_retirement_activation_v177(&previous, &mut retirement_bookkeeping_ok_v177);
                                                next_registry_refresh_v177 = Instant::now() + Duration::from_secs(1800);
                                                let fallback_limit = certified_concurrency_for_model_v1(&state, &previous);
                                                let (runtime, client) = start_checked_idle_runtime_v177(
                                                    &plan.fallback_config, &plan.fallback_acceleration, fallback_limit)?;
                                                println!("MODEL_MIGRATION_ROLLBACK={previous}");
                                                (runtime, client, previous)
                                            }
                                        };
                                        runtime_acceleration = runtime.acceleration().to_string();
                                        _managed_llama = Some(runtime);
                                        llama = Some(client);
                                        active_selected_model = Some(actual_model.clone());
                                        base_heartbeat = ProductionHeartbeatV1::from_node_state(
                                            &state, env!("CARGO_PKG_VERSION"), "laptop", &[]);
                                        operational_limit_v1 = apply_active_model_heartbeat_v1(
                                            &mut base_heartbeat, &state, &actual_model)?;
                                        active_capability = base_heartbeat.model_capability.clone();
                                        active_runtime = base_heartbeat.runtime.clone();
                                        base_heartbeat.runtime_acceleration = runtime_acceleration.clone();
                                        base_heartbeat.concurrency_limit = operational_limit_v1;
                                        poll_capabilities = base_heartbeat.capabilities.clone();
                                        if stop.load(Ordering::Acquire) {
                                            return Ok(());
                                        }
                                        // Never resume polling until the healthy active
                                        // model's readiness has been acknowledged.
                                        send_heartbeat(&http, &auth_client, &mut auth, &base_heartbeat)?;
                                        last_idle_heartbeat = Instant::now();
                                        println!("MODEL_MIGRATION_READY_MODEL={actual_model}");
                                        continue;
                                    }
                                    Ok(false) => {}
                                    Err(error) => {
                                        // A lost response may have withdrawn assignment.
                                        // Reassert only the unchanged, healthy old runtime.
                                        println!("MODEL_MIGRATION_PERMIT_ERROR={error}");
                                        send_heartbeat(&http, &auth_client, &mut auth, &base_heartbeat)?;
                                        last_idle_heartbeat = Instant::now();
                                    }
                                }
                            }
                        }
                        Ok((None, _fresh)) => {
                            println!("MODEL_REGISTRY_REFRESHED_NO_SWITCH=true");
                            #[cfg(any(target_os = "windows", target_os = "macos"))]
                            if retirement_bookkeeping_ok_v177 {
                                if let (Some(runtime), Some(client)) = (_managed_llama.as_ref(), llama.as_ref()) {
                                    match retire_idle_model_v177(
                                        &_fresh, &state, &previous, runtime, client,
                                        &mut base_heartbeat, &http, &auth_client, &mut auth,
                                        &hardware, &public_wallet.wallet_address, &stop,
                                    ) {
                                        Ok(true) => {
                                            if stop.load(Ordering::Acquire) { return Ok(()); }
                                            state = NodeState::detect();
                                            base_heartbeat = ProductionHeartbeatV1::from_node_state(
                                                &state, env!("CARGO_PKG_VERSION"), "laptop", &[]);
                                            operational_limit_v1 = apply_active_model_heartbeat_v1(
                                                &mut base_heartbeat, &state, &previous)?;
                                            active_capability = base_heartbeat.model_capability.clone();
                                            active_runtime = base_heartbeat.runtime.clone();
                                            base_heartbeat.runtime_acceleration = runtime_acceleration.clone();
                                            base_heartbeat.concurrency_limit = operational_limit_v1;
                                            poll_capabilities = base_heartbeat.capabilities.clone();
                                            send_heartbeat(&http, &auth_client, &mut auth, &base_heartbeat)?;
                                            last_idle_heartbeat = Instant::now();
                                            println!("MODEL_RETIREMENT_ROSTER_REFRESHED=true");
                                            continue;
                                        }
                                        Ok(false) => {
                                            if stop.load(Ordering::Acquire) { return Ok(()); }
                                        }
                                        Err(error) => {
                                            // An uncertain withdrawal or failed replacement health
                                            // must never be followed by a stale online heartbeat.
                                            return Err(format!("model_retirement_idle_guard_failed:{error}"));
                                        }
                                    }
                                }
                            }
                        },
                        Err(error) => println!("MODEL_REGISTRY_REFRESH_DEFERRED={error}"),
                    }
                }
            }
            if last_idle_heartbeat.elapsed()
                >= Duration::from_secs(15)
            {
                match send_heartbeat(
                    &http,
                    &auth_client,
                    &mut auth,
                    &base_heartbeat,
                ) {
                    Ok(status_v1) => {
                        println!(
                            "IDLE_HEARTBEAT_HTTP_STATUS={status_v1}"
                        );
                    }

                    Err(error_v1)
                        if transient_node_transport_error_v1(
                            &error_v1
                        ) =>
                    {
                        println!(
                            "IDLE_HEARTBEAT_TRANSIENT_ERROR={error_v1}"
                        );
                    }

                    Err(error_v1) => return Err(error_v1),
                }

                last_idle_heartbeat = Instant::now();
            }

            thread::sleep(Duration::from_millis(500));
            continue;
        }

        if let Some((client,store))=control_session_v1.as_ref(){
            let admission=(||->Result<(),String>{
                use crate::core::node_control_v1::LocalIntent;
                if !controlled_local_running_v1(&stop){
                    return Err("controlled_local_stop".into());
                }
                let wallet=public_wallet.wallet_address.to_ascii_lowercase();
                let fresh=client.poll(store,&wallet,private_key.as_str(),
                    &auth.access_token,LocalIntent::Running)?;
                if !fresh.fresh()||!controlled_local_running_v1(&stop){
                    return Err("controlled_batch_authorization_expired".into());
                }
                crate::core::controlled_execution_v1::validate_dispatch_batch_v1(
                    &tasks_v1,&hardware,active_selected_model.as_deref(),
                    active_capability.as_deref(),&fresh.snapshot,operational_limit_v1)
            })();
            if let Err(error)=admission{
                queued_claimed_tasks_v1.clear();
                println!("CONTROLLED_BATCH_ADMISSION=HELD reason={error}");
                thread::sleep(Duration::from_secs(2));
                continue;
            }
        }

        // Determine one neural execution model for this concurrent
        // batch. Any already-claimed task targeting another model is
        // retained locally for the next drained batch.
        let current_active_model_v1 =
            active_selected_model.as_deref().and_then(|selected_v1| {
                state
                    .models
                    .iter()
                    .find(|model_v1| {
                        model_v1.selected_model == selected_v1
                    })
                    .map(|model_v1| {
                        crate::core::execution_model::ActiveModelV1 {
                            selected_model:
                                model_v1.selected_model.clone(),
                            capability:
                                model_v1.capability.clone(),
                            runtime:
                                model_v1.runtime.clone(),
                            tier:
                                model_v1.tier,
                        }
                    })
            });

        let mut batch_model_v1: Option<String> = None;
        let mut batch_company_runtime_v1:
            Option<crate::core::company_model::CompanyModelRuntimeKeyV1> = None;
        let mut batch_company_mode_set_v1 = false;
        let mut executable_tasks_v1 = Vec::new();

        for task_v1 in tasks_v1 {
            if reject_invalid_task_admission_v171(
                &http,
                &auth_client,
                &mut auth,
                &task_v1,
                &public_wallet.wallet_address,
                &hardware,
                private_key.as_str(),
            )? {
                continue;
            }

            let company_runtime_v1 =
                match task_v1.company_model.as_ref() {
                    Some(contract_v1) => {
                        if !crate::core::company_model_http::
                            company_model_node_enabled_v1()
                        {
                            return Err("hive_inference_feature_disabled".into());
                        }
                        Some(crate::core::company_model::
                            runtime_key_for_contract_v1(
                                &state,
                                contract_v1,
                                task_v1.selected_model.as_deref(),
                            )?)
                    }
                    None => None,
                };

            if !batch_company_mode_set_v1 {
                batch_company_runtime_v1 = company_runtime_v1.clone();
                batch_company_mode_set_v1 = true;
            } else if batch_company_runtime_v1 != company_runtime_v1 {
                println!("HIVE_TASK_DEFERRED_FOR_ADAPTER_AFFINITY={}",
                    task_v1.task_id_text());
                queued_claimed_tasks_v1.push(task_v1);
                continue;
            }

            let target_v1 =
                if let Some(company_v1) = company_runtime_v1.as_ref() {
                    let model_v1 = state.models.iter().find(|model_v1| {
                        model_v1.selected_model.eq_ignore_ascii_case(
                            &company_v1.base_model_id
                        ) && model_v1.status == "ready"
                            && model_v1.capacity_status
                                == crate::core::capacity::CapacityStatus::Certified
                            && model_v1.certified_concurrency.unwrap_or(0) > 0
                    }).ok_or_else(|| "hive_certified_base_unavailable".to_string())?;

                    if let Some(required_v1) = task_v1.required_model.as_deref() {
                        if required_v1.starts_with("Neural-Inference")
                            && required_v1 != "Neural-Inference"
                            && required_v1 != model_v1.capability
                        {
                            return Err("hive_required_model_mismatch".into());
                        }
                    }

                    Some(crate::core::execution_model::ActiveModelV1 {
                        selected_model: model_v1.selected_model.clone(),
                        capability: model_v1.capability.clone(),
                        runtime: model_v1.runtime.clone(),
                        tier: model_v1.tier,
                    })
                } else {
                    crate::core::execution_model::certified_model_for_task(
                        &state,
                        &task_v1,
                        current_active_model_v1.as_ref(),
                    )?
                };

            if let Some(target_v1) = target_v1 {
                if let Some(batch_model_id_v1) =
                    batch_model_v1.as_deref()
                {
                    if batch_model_id_v1
                        != target_v1.selected_model
                    {
                        println!(
                            "CLAIMED_TASK_DEFERRED_FOR_MODEL_AFFINITY={}",
                            task_v1.task_id_text()
                        );

                        queued_claimed_tasks_v1.push(task_v1);
                        continue;
                    }
                } else {
                    batch_model_v1 =
                        Some(target_v1.selected_model.clone());
                }
            }

            executable_tasks_v1.push(task_v1);
        }

        if batch_model_v1.is_none()
            && active_company_runtime_v1.is_some()
            && batch_company_runtime_v1.is_none()
        {
            batch_model_v1 = Some(active_selected_model.clone()
                .ok_or_else(|| "hive_clean_base_restore_model_missing".to_string())?);
        }

        if let Some(batch_model_id_v1) =
            batch_model_v1.as_deref()
        {
            let target_state_v1 = state
                .models
                .iter()
                .find(|model_v1| {
                    model_v1.selected_model == batch_model_id_v1
                })
                .ok_or_else(|| {
                    format!(
                        "certified_model_state_missing:{}",
                        batch_model_id_v1
                    )
                })?;

            let target_v1 =
                crate::core::execution_model::ActiveModelV1 {
                    selected_model:
                        target_state_v1.selected_model.clone(),
                    capability:
                        target_state_v1.capability.clone(),
                    runtime:
                        target_state_v1.runtime.clone(),
                    tier:
                        target_state_v1.tier,
                };

            let switch_required_v1 =
                crate::core::execution_model::runtime_switch_required(
                    active_selected_model.as_deref(),
                    &target_v1,
                ) || active_company_runtime_v1 != batch_company_runtime_v1;

            println!(
                "MODEL_RUNTIME_SWITCH_REQUIRED={switch_required_v1}"
            );

            if switch_required_v1 {
                if control_session_v1.is_some(){
                    return Err("controlled_model_switch_requires_idle_maintenance".into());
                }

                #[cfg(any(target_os = "windows", target_os = "macos"))]
                note_retirement_activation_v177(batch_model_id_v1, &mut retirement_bookkeeping_ok_v177);
                if env::var("EDGESWARM_LLAMA_BASE_URL")
                    .ok()
                    .filter(|value_v1| !value_v1.trim().is_empty())
                    .is_some()
                {
                    return Err(
                        "external_runtime_model_switch_unsupported".into()
                    );
                }

                llama = None;
                _managed_llama = None;

                let model_path_v1 =
                    resolve_active_model_path_v1(batch_model_id_v1)?;

                let desired_acceleration_v1 =
                    target_state_v1.acceleration.clone();

                let mut config_v1 =
                    execution_config_for_certified_model_v1(
                        model_path_v1,
                        &desired_acceleration_v1,
                        batch_model_id_v1,
                    )?;

                if let Some(company_v1) = batch_company_runtime_v1.as_ref() {
                    if !company_v1.base_model_id.eq_ignore_ascii_case(
                        batch_model_id_v1
                    ) {
                        return Err("hive_active_base_mismatch".into());
                    }
                    config_v1.lora_adapter_path = Some(company_v1.adapter_path.clone());
                }

                let runtime_v1 =
                    ManagedRuntimeV1::start(Engine::LlamaCpp, &config_v1)?;

                runtime_acceleration =
                    runtime_v1.acceleration().to_string();

                let client_v1 = ProductionLlamaClient::new_owned_v190(&runtime_v1)?;

                client_v1.health_check()?;

                _managed_llama = Some(runtime_v1);
                llama = Some(client_v1);

                // Only mark the adapter active after the runtime health check.
                active_company_runtime_v1 = batch_company_runtime_v1.clone();

                active_selected_model =
                    Some(target_v1.selected_model.clone());

                active_capability =
                    Some(target_v1.capability.clone());

                active_runtime =
                    Some(target_v1.runtime.clone());

                operational_limit_v1 =
                    certified_concurrency_for_model_v1(
                        &state,
                        batch_model_id_v1,
                    );

                // V1 Company Model execution is serial, even if the
                // base model is certified for concurrent normal inference.
                if active_company_runtime_v1.is_some() {
                    operational_limit_v1 = 1;
                }

                if single_task_mode_v1 {
                    operational_limit_v1 = 1;
                }

                apply_active_model_heartbeat_v1(
                    &mut base_heartbeat,
                    &state,
                    batch_model_id_v1,
                )?;

                base_heartbeat.concurrency_limit =
                    operational_limit_v1;

                base_heartbeat.runtime_acceleration =
                    runtime_acceleration.clone();

                println!(
                    "ACTIVE_EXECUTION_MODEL={}",
                    batch_model_id_v1
                );

                println!(
                    "ACTIVE_EXECUTION_CERTIFIED_CONCURRENCY={}",
                    operational_limit_v1
                );

                println!("MODEL_RUNTIME_SWITCH_COMPLETE=true");
            }
        }

        if executable_tasks_v1.len()
            > usize::from(operational_limit_v1)
        {
            let overflow_v1 = executable_tasks_v1
                .split_off(usize::from(operational_limit_v1));

            let mut next_queue_v1 = overflow_v1;
            next_queue_v1.extend(queued_claimed_tasks_v1);

            queued_claimed_tasks_v1 = next_queue_v1;
        }

        if executable_tasks_v1.is_empty() {
            continue;
        }

        let active_ids_v1 = executable_tasks_v1
            .iter()
            .map(TaskEnvelope::task_id_text)
            .collect::<Vec<_>>();

        let mut active_heartbeat_v1=if control_session_v1.is_some(){
            let mut heartbeat=base_heartbeat.clone();
            heartbeat.current_task_ids=active_ids_v1.clone();
            heartbeat
        }else{
            ProductionHeartbeatV1::from_node_state(
                &state,env!("CARGO_PKG_VERSION"),"laptop",&active_ids_v1)
        };

        if control_session_v1.is_none(){
        if let Some(selected_model_v1) =
            active_selected_model.as_deref()
        {
            apply_active_model_heartbeat_v1(
                &mut active_heartbeat_v1,
                &state,
                selected_model_v1,
            )?;

            active_heartbeat_v1.runtime_acceleration =
                runtime_acceleration.clone();
        }

        }

        active_heartbeat_v1.concurrency_limit =
            operational_limit_v1;

        send_heartbeat(
            &http,
            &auth_client,
            &mut auth,
            &active_heartbeat_v1,
        )?;

        println!(
            "CONCURRENT_TASK_BATCH_SIZE={}",
            executable_tasks_v1.len()
        );

        println!(
            "CURRENT_TASK_IDS={}",
            active_ids_v1.join(",")
        );

        // TASK_WORKER_CONCURRENCY_V1
        // Workers report completion to the single dispatcher. A finished
        // slot can be refilled immediately while sibling workers continue.
        let (
            completion_tx_v1,
            completion_rx_v1
        ) = mpsc::channel::<(
            String,
            Result<TaskWorkerOutcomeV1, String>
        )>();

        let mut active_worker_ids_v1 =
            Vec::<String>::new();

        for task_v1 in executable_tasks_v1 {
            let task_id_v1 =
                task_v1.task_id_text();

            if active_worker_ids_v1
                .iter()
                .any(|active_id_v1| {
                    active_id_v1 == &task_id_v1
                })
            {
                println!(
                    "DUPLICATE_ACTIVE_TASK_SUPPRESSED={}",
                    task_id_v1
                );
                continue;
            }

            println!("TASK_CLAIMED=true");
            println!("TASK_ID={task_id_v1}");

            let tx_v1 =
                completion_tx_v1.clone();

            let llama_v1 =
                llama.clone();

            let auth_v1 =
                if control_session_v1.is_some(){
                    auth.clone()
                }else{read_auth()?};

            let wallet_v1 =
                public_wallet.wallet_address.clone();

            let hardware_v1 =
                hardware.clone();

            let private_key_v1 =
                Zeroizing::new(
                    private_key.as_str().to_string()
                );

            let selected_model_v1 =
                active_selected_model.clone();

            let capability_v1 =
                active_capability.clone();

            let runtime_v1 =
                active_runtime.clone();

            let acceleration_v1 =
                runtime_acceleration.clone();

            let capabilities_v1 =
                poll_capabilities.clone();

            let company_runtime_v1 = active_company_runtime_v1.clone();

            let stop_v1 =
                stop.clone();

            let task_id_for_thread_v1 =
                task_id_v1.clone();

            thread::spawn(move || {
                let result_v1 =
                    std::panic::catch_unwind(
                        std::panic::AssertUnwindSafe(|| {
                            run_claimed_task_worker_v1(
                                task_v1,
                                llama_v1,
                                auth_v1,
                                wallet_v1,
                                hardware_v1,
                                private_key_v1,
                                selected_model_v1,
                                capability_v1,
                                runtime_v1,
                                acceleration_v1,
                                capabilities_v1,
                                company_runtime_v1,
                                stop_v1,
                            )
                        })
                    );

                let outcome_v1 =
                    match result_v1 {
                        Ok(result_v1) =>
                            result_v1,

                        Err(_) =>
                            Err(format!(
                                "task_worker_panicked:{}",
                                task_id_for_thread_v1
                            ))
                    };

                let _ =
                    tx_v1.send((
                        task_id_for_thread_v1,
                        outcome_v1
                    ));
            });

            active_worker_ids_v1
                .push(task_id_v1);
        }

        #[cfg(any(target_os="linux",windows))]
        let mut engine_task_failed_v190=false;
        while !active_worker_ids_v1.is_empty() {
            let completion=if control_session_v1.is_some(){
                match completion_rx_v1.recv_timeout(Duration::from_secs(5)){
                    Ok(result)=>Some(result),
                    Err(mpsc::RecvTimeoutError::Timeout)=>None,
                    Err(mpsc::RecvTimeoutError::Disconnected)=>
                        return Err("task_worker_completion_channel_closed".into()),
                }
            }else{
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    loop {
                        match completion_rx_v1.recv_timeout(Duration::from_secs(1)) {
                            Ok(done) => break Some(done),
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                // Only admissions change. Preserve in-flight IDs and results.
                                mac_pressure_192.poll();
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) =>
                                return Err("task_worker_completion_channel_closed".into()),
                        }
                    }
                }
                #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                {
                    Some(completion_rx_v1.recv()
                        .map_err(|_|"task_worker_completion_channel_closed".to_string())?)
                }
            };
            if let Some((completed_task_id_v1,completed_outcome_v1))=completion{
            #[cfg(any(target_os="linux",windows))]
            if completed_outcome_v1.is_err()
                &&matches!(active_runtime.as_deref(),Some("zinc"|"gizinfer")){
                engine_task_failed_v190=true;
            }
            active_worker_ids_v1.retain(
                |task_id_v1|
                    task_id_v1 !=
                    &completed_task_id_v1
            );

            let completed_outcome_v1 =
                match completed_outcome_v1 {
                    Ok(outcome_v1) =>
                        Some(outcome_v1),

                    Err(error_v1) => {
                        println!(
                            "TASK_WORKER_FAILED_NON_FATAL={} ERROR={}",
                            completed_task_id_v1,
                            error_v1
                        );
                        None
                    }
                };

            if control_session_v1.is_none(){auth=read_auth()?;}

            println!(
                "TASK_WORKER_COMPLETED={}",
                completed_task_id_v1
            );

            let correction_requested_v1 =
                completed_outcome_v1
                    .as_ref()
                    .map(|outcome_v1| {
                        outcome_v1.correction_requested
                    })
                    .unwrap_or(false);

            // Correction redelivery remains exclusively dispatcher-owned.
            if correction_requested_v1 && control_session_v1.is_none() {
                let mut correction_v1 = None;

                for attempt_v1 in 1..=3u8 {
                    if stop.load(Ordering::Acquire) {
                        println!(
                            "CORRECTION_WAIT_STOP_REQUESTED=true"
                        );
                        break;
                    }

                    println!(
                        "CORRECTION_REDELIVERY_ATTEMPT={attempt_v1}"
                    );

                    // A correction poll may claim unrelated work, so it must also fit.
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    if mac_pressure_192.poll().spare(operational_limit_v1, active_worker_ids_v1.len()) == 0 {
                        println!("MACOS_RESOURCE_CORRECTION_POLL_HELD=true");
                        break;
                    }
                    match poll_once_with_limit_worker_v1(
                        &http,
                        &auth_client,
                        &mut auth,
                        &hardware,
                        &poll_capabilities,1,
                    ) {
                        Ok(poll_v1) => {
                            for candidate_v1 in
                                tasks_from_poll_v1(poll_v1)
                            {
                                if reject_invalid_task_admission_v171(
                                    &http,
                                    &auth_client,
                                    &mut auth,
                                    &candidate_v1,
                                    &public_wallet.wallet_address,
                                    &hardware,
                                    private_key.as_str(),
                                )? {
                                    continue;
                                }

                                if candidate_v1.task_id_text()
                                    == completed_task_id_v1
                                {
                                    correction_v1 =
                                        Some(candidate_v1);
                                } else {
                                    let candidate_id_v1 =
                                        candidate_v1.task_id_text();

                                    let duplicate_v1 =
                                        active_worker_ids_v1
                                            .iter()
                                            .any(|active_id_v1| {
                                                active_id_v1 ==
                                                    &candidate_id_v1
                                            }) ||
                                        queued_claimed_tasks_v1
                                            .iter()
                                            .any(|queued_v1| {
                                                queued_v1
                                                    .task_id_text() ==
                                                    candidate_id_v1
                                            });

                                    if duplicate_v1 {
                                        println!(
                                            "DUPLICATE_ACTIVE_OR_QUEUED_TASK_SUPPRESSED={}",
                                            candidate_id_v1
                                        );
                                    } else {
                                        println!(
                                            "CORRECTION_UNRELATED_TASK_QUEUED={}",
                                            candidate_id_v1
                                        );

                                        queued_claimed_tasks_v1
                                            .push(candidate_v1);
                                    }
                                }
                            }
                        }

                        Err(error_v1) => {
                            println!(
                                "CORRECTION_REDELIVERY_POLL_ERROR={error_v1}"
                            );
                        }
                    }

                    if correction_v1.is_some() {
                        break;
                    }

                    if attempt_v1 < 3 {
                        thread::sleep(
                            Duration::from_millis(500)
                        );
                    }
                }

                // ADAPTIVE_CORRECTION_PROGRESS_V1
                // Dispatcher redelivery re-enters
                // run_claimed_task_worker_v1. This naturally creates
                // a fresh executionId, generation.started sequence=1,
                // periodic progress, and final progress.
                if let Some(correction_task_v1) =
                    correction_v1
                {
                    let correction_company_v1 =
                        match correction_task_v1.company_model.as_ref() {
                            Some(contract_v1) => {
                                if !crate::core::company_model_http::
                                    company_model_node_enabled_v1()
                                {
                                    return Err("hive_inference_feature_disabled".into());
                                }
                                Some(crate::core::company_model::
                                    runtime_key_for_contract_v1(
                                        &state,
                                        contract_v1,
                                        correction_task_v1.selected_model.as_deref(),
                                    )?)
                            }
                            None => None,
                        };

                    if correction_company_v1 != active_company_runtime_v1 {
                        println!("HIVE_CORRECTION_DEFERRED_FOR_ADAPTER_AFFINITY={}",
                            correction_task_v1.task_id_text());
                        queued_claimed_tasks_v1.push(correction_task_v1);
                        continue;
                    }

                    let correction_id_v1 =
                        correction_task_v1.task_id_text();

                    let tx_v1 =
                        completion_tx_v1.clone();

                    let llama_v1 =
                        llama.clone();

                    let auth_v1 =
                        read_auth()?;

                    let wallet_v1 =
                        public_wallet.wallet_address.clone();

                    let hardware_v1 =
                        hardware.clone();

                    let private_key_v1 =
                        Zeroizing::new(
                            private_key.as_str().to_string()
                        );

                    let selected_model_v1 =
                        active_selected_model.clone();

                    let capability_v1 =
                        active_capability.clone();

                    let runtime_v1 =
                        active_runtime.clone();

                    let acceleration_v1 =
                        runtime_acceleration.clone();

                    let capabilities_v1 =
                        poll_capabilities.clone();

                    let company_runtime_v1 = active_company_runtime_v1.clone();

                    let stop_v1 =
                        stop.clone();

                    let correction_id_for_thread_v1 =
                        correction_id_v1.clone();

                    thread::spawn(move || {
                        let result_v1 =
                            std::panic::catch_unwind(
                                std::panic::AssertUnwindSafe(|| {
                                    run_claimed_task_worker_v1(
                                        correction_task_v1,
                                        llama_v1,
                                        auth_v1,
                                        wallet_v1,
                                        hardware_v1,
                                        private_key_v1,
                                        selected_model_v1,
                                        capability_v1,
                                        runtime_v1,
                                        acceleration_v1,
                                        capabilities_v1,
                                        company_runtime_v1,
                                        stop_v1,
                                    )
                                })
                            );

                        let outcome_v1 =
                            match result_v1 {
                                Ok(result_v1) =>
                                    result_v1,

                                Err(_) =>
                                    Err(format!(
                                        "task_worker_panicked:{}",
                                        correction_id_for_thread_v1
                                    ))
                            };

                        let _ =
                            tx_v1.send((
                                correction_id_for_thread_v1,
                                outcome_v1
                            ));
                    });

                    active_worker_ids_v1
                        .push(correction_id_v1);

                    println!(
                        "CORRECTION_REDELIVERY_SUCCESS=true"
                    );
                } else {
                    println!(
                        "CORRECTION_REDELIVERY_TIMEOUT=true"
                    );
                    println!(
                        "CORRECTION_REDELIVERY_NON_FATAL=true"
                    );
                }
            }

            }

            if control_session_v1.is_some(){
                if active_worker_ids_v1.is_empty(){break;}
                if !controlled_refresh_dispatch_auth_v1(&mut auth){
                    println!("CONTROLLED_REFILL=AUTH_HELD");
                    continue;
                }
            }

            // Heartbeat immediately reflects the slot that just finished.
            let mut active_snapshot_v1=if control_session_v1.is_some(){
                let mut h=base_heartbeat.clone();
                h.current_task_ids=active_worker_ids_v1.clone();
                h
            }else{
                ProductionHeartbeatV1::from_node_state(
                    &state,
                    env!("CARGO_PKG_VERSION"),
                    "laptop",
                    &active_worker_ids_v1,
                )
            };
            if control_session_v1.is_none(){


            if let Some(selected_model_v1) =
                active_selected_model.as_deref()
            {
                apply_active_model_heartbeat_v1(
                    &mut active_snapshot_v1,
                    &state,
                    selected_model_v1,
                )?;

                active_snapshot_v1
                    .runtime_acceleration =
                    runtime_acceleration.clone();
            }

            }

            active_snapshot_v1.concurrency_limit =
                operational_limit_v1;

            if let Err(error)=send_heartbeat(
                &http,&auth_client,&mut auth,&active_snapshot_v1){
                if control_session_v1.is_some(){
                    println!("CONTROLLED_ACTIVE_HEARTBEAT=HELD");
                    continue;
                }
                return Err(error);
            }

            if stop.load(Ordering::Acquire)
                || single_task_mode_v1
                || !queued_claimed_tasks_v1.is_empty()
                || active_worker_ids_v1.is_empty()
            {
                continue;
            }

            let free_slots_v1 =
                usize::from(operational_limit_v1)
                    .saturating_sub(
                        active_worker_ids_v1.len()
                    );

            if free_slots_v1 == 0 {
                continue;
            }

            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let free_slots_v1 = mac_pressure_192.poll()
                .spare(operational_limit_v1, active_worker_ids_v1.len()).min(free_slots_v1);
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if free_slots_v1 == 0 {
                // In-flight work keeps its real task IDs. Drain before holding.
                continue;
            }
            let refill_before_v1=if let Some((client,store))=control_session_v1.as_ref(){
                use crate::core::node_control_v1::{LocalIntent,Mode};
                if !controlled_local_running_v1(&stop){continue;}
                match client.poll(store,&public_wallet.wallet_address.to_ascii_lowercase(),
                    private_key.as_str(),&auth.access_token,LocalIntent::Running){
                    Ok(f) if f.fresh() && f.snapshot.mode==Mode::Active
                        && controlled_local_running_v1(&stop)=>Some(f.snapshot),
                    _=>{
                        println!("CONTROLLED_REFILL=HELD");
                        continue;
                    }
                }
            }else{None};

            let refill_poll_v1 =
                match poll_once_with_limit_worker_v1(
                    &http,
                    &auth_client,
                    &mut auth,
                    &hardware,
                    &poll_capabilities,
                    free_slots_v1 as u16,
                ) {
                    Ok(poll_v1) =>
                        poll_v1,

                    Err(error_v1)
                        if transient_node_transport_error_v1(
                            &error_v1
                        ) =>
                    {
                        println!(
                            "REFILL_POLL_TRANSIENT_ERROR={error_v1}"
                        );
                        continue;
                    }

                    Err(_) if control_session_v1.is_some()=>{
                        println!("CONTROLLED_REFILL=TRANSPORT_HELD");
                        continue;
                    }
                    Err(error_v1) => return Err(error_v1),
                };

            if refill_poll_v1.blocked {
                println!(
                    "REFILL_POLL_BLOCKED=true"
                );
                continue;
            }

            let refill_tasks_v1=tasks_from_poll_v1(refill_poll_v1);
            if let Some((client,store))=control_session_v1.as_ref(){
                if refill_tasks_v1.is_empty(){continue;}
                let admitted=(||->Result<(),String>{
                    use crate::core::node_control_v1::LocalIntent;
                    let before=refill_before_v1.as_ref()
                        .ok_or("controlled_refill_snapshot_missing")?;
                    let after=client.poll(store,&public_wallet.wallet_address.to_ascii_lowercase(),
                        private_key.as_str(),&auth.access_token,LocalIntent::Running)?;
                    if !after.fresh()||!controlled_local_running_v1(&stop){
                        return Err("controlled_refill_authorization_expired".into());
                    }
                    crate::core::controlled_execution_v1::validate_refill_batch_v1(
                        &refill_tasks_v1,&hardware,active_selected_model.as_deref(),
                        active_capability.as_deref(),before,&after.snapshot,
                        &active_worker_ids_v1,free_slots_v1 as u16)
                })();
                if let Err(error)=admitted{
                    println!("CONTROLLED_REFILL=HELD reason={error}");
                    continue;
                }
                println!("CONTROLLED_REFILL_ADMISSION=PASS");
            }

            for refill_task_v1 in refill_tasks_v1 {
                if reject_invalid_task_admission_v171(
                    &http,
                    &auth_client,
                    &mut auth,
                    &refill_task_v1,
                    &public_wallet.wallet_address,
                    &hardware,
                    private_key.as_str(),
                )? {
                    continue;
                }

                let refill_id_v1 =
                    refill_task_v1.task_id_text();

                let duplicate_v1 =
                    active_worker_ids_v1
                        .iter()
                        .any(|active_id_v1| {
                            active_id_v1 ==
                                &refill_id_v1
                        }) ||
                    queued_claimed_tasks_v1
                        .iter()
                        .any(|queued_v1| {
                            queued_v1.task_id_text() ==
                                refill_id_v1
                        });

                if duplicate_v1 {
                    println!(
                        "DUPLICATE_ACTIVE_OR_QUEUED_TASK_SUPPRESSED={}",
                        refill_id_v1
                    );
                    continue;
                }

                if active_worker_ids_v1.len()
                    >= usize::from(
                        operational_limit_v1
                    )
                {
                    queued_claimed_tasks_v1
                        .push(refill_task_v1);
                    continue;
                }

                let current_model_v1 =
                    active_selected_model
                        .as_deref()
                        .and_then(|selected_v1| {
                            state.models
                                .iter()
                                .find(|model_v1| {
                                    model_v1.selected_model
                                        == selected_v1
                                })
                                .map(|model_v1| {
                                    crate::core::execution_model::ActiveModelV1 {
                                        selected_model:
                                            model_v1.selected_model.clone(),
                                        capability:
                                            model_v1.capability.clone(),
                                        runtime:
                                            model_v1.runtime.clone(),
                                        tier:
                                            model_v1.tier,
                                    }
                                })
                        });

                let refill_target_v1 =
                    crate::core::execution_model::certified_model_for_task(
                        &state,
                        &refill_task_v1,
                        current_model_v1.as_ref(),
                    )?;

                let refill_company_v1 =
                    match refill_task_v1.company_model.as_ref() {
                        Some(contract_v1) => {
                            if !crate::core::company_model_http::
                                company_model_node_enabled_v1()
                            {
                                return Err("hive_inference_feature_disabled".into());
                            }
                            Some(crate::core::company_model::
                                runtime_key_for_contract_v1(
                                    &state,
                                    contract_v1,
                                    refill_task_v1.selected_model.as_deref(),
                                )?)
                        }
                        None => None,
                    };

                if refill_company_v1 != active_company_runtime_v1 {
                    println!("HIVE_REFILL_DEFERRED_FOR_ADAPTER_AFFINITY={}",
                        refill_task_v1.task_id_text());
                    queued_claimed_tasks_v1.push(refill_task_v1);
                    continue;
                }

                if let Some(target_v1) =
                    refill_target_v1.as_ref()
                {
                    if active_selected_model
                        .as_deref()
                        != Some(
                            target_v1
                                .selected_model
                                .as_str()
                        )
                    {
                        println!(
                            "REFILL_DEFERRED_FOR_MODEL_AFFINITY={}",
                            refill_task_v1.task_id_text()
                        );

                        queued_claimed_tasks_v1
                            .push(refill_task_v1);

                        continue;
                    }
                }

                let tx_v1 =
                    completion_tx_v1.clone();

                let llama_v1 =
                    llama.clone();

                let auth_v1 =
                    if control_session_v1.is_some(){
                    auth.clone()
                }else{read_auth()?};

                let wallet_v1 =
                    public_wallet.wallet_address.clone();

                let hardware_v1 =
                    hardware.clone();

                let private_key_v1 =
                    Zeroizing::new(
                        private_key.as_str().to_string()
                    );

                let selected_model_v1 =
                    active_selected_model.clone();

                let capability_v1 =
                    active_capability.clone();

                let runtime_v1 =
                    active_runtime.clone();

                let acceleration_v1 =
                    runtime_acceleration.clone();

                let capabilities_v1 =
                    poll_capabilities.clone();

                let company_runtime_v1 = active_company_runtime_v1.clone();

                let stop_v1 =
                    stop.clone();

                let refill_id_for_thread_v1 =
                    refill_id_v1.clone();

                thread::spawn(move || {
                    let result_v1 =
                        std::panic::catch_unwind(
                            std::panic::AssertUnwindSafe(|| {
                                run_claimed_task_worker_v1(
                                    refill_task_v1,
                                    llama_v1,
                                    auth_v1,
                                    wallet_v1,
                                    hardware_v1,
                                    private_key_v1,
                                    selected_model_v1,
                                    capability_v1,
                                    runtime_v1,
                                    acceleration_v1,
                                    capabilities_v1,
                                    company_runtime_v1,
                                    stop_v1,
                                )
                            })
                        );

                    let outcome_v1 =
                        match result_v1 {
                            Ok(result_v1) =>
                                result_v1,

                            Err(_) =>
                                Err(format!(
                                    "task_worker_panicked:{}",
                                    refill_id_for_thread_v1
                                ))
                        };

                    let _ =
                        tx_v1.send((
                            refill_id_for_thread_v1,
                            outcome_v1
                        ));
                });

                active_worker_ids_v1
                    .push(refill_id_v1);

                println!(
                    "TASK_SLOT_REFILLED_IMMEDIATELY=true"
                );
            }

            let mut refill_snapshot_v1=if control_session_v1.is_some(){
                let mut h=base_heartbeat.clone();
                h.current_task_ids=active_worker_ids_v1.clone();
                h
            }else{
                ProductionHeartbeatV1::from_node_state(
                    &state,
                    env!("CARGO_PKG_VERSION"),
                    "laptop",
                    &active_worker_ids_v1,
                )
            };
            if control_session_v1.is_none(){


            if let Some(selected_model_v1) =
                active_selected_model.as_deref()
            {
                apply_active_model_heartbeat_v1(
                    &mut refill_snapshot_v1,
                    &state,
                    selected_model_v1,
                )?;

                refill_snapshot_v1
                    .runtime_acceleration =
                    runtime_acceleration.clone();
            }

            }

            refill_snapshot_v1.concurrency_limit =
                operational_limit_v1;

            if let Err(error)=send_heartbeat(
                &http,&auth_client,&mut auth,&refill_snapshot_v1){
                if control_session_v1.is_some(){
                    println!("CONTROLLED_ACTIVE_HEARTBEAT=HELD");
                    continue;
                }
                return Err(error);
            }
        }

        if let Some((client,store))=control_session_v1.as_ref(){
            use crate::core::node_control_v1::{LocalIntent,Mode};
            #[cfg(any(target_os="linux",windows))]
            if matches!(active_runtime.as_deref(),Some("zinc"|"gizinfer")){
                if engine_task_failed_v190{
                    withdraw_engine_v190!();
                    continue;
                }
                if controlled_local_running_v1(&stop){
                    let record=maintenance_journal_v1.as_ref()
                        .ok_or("maintenance_journal_missing")?.latest()?;
                    if let Err(error)=engine_v190::require_active_approval(
                        &state,active_selected_model.as_deref().unwrap_or(""),
                        record.as_ref(),false){
                        println!("ENGINE_POST_TASK_APPROVAL_WITHDRAWN={error}");
                        withdraw_engine_v190!();
                        continue;
                    }
                }
            }
            let fresh=if controlled_local_running_v1(&stop)
                && controlled_refresh_dispatch_auth_v1(&mut auth){
                client.poll(store,&public_wallet.wallet_address.to_ascii_lowercase(),
                    private_key.as_str(),&auth.access_token,LocalIntent::Running).ok()
            }else{None};
            let active=!single_task_mode_v1 && fresh.as_ref().is_some_and(|f|
                f.fresh()&&f.snapshot.mode==Mode::Active)
                &&controlled_local_running_v1(&stop);
            let mut cleared=if active{
                base_heartbeat.clone()
            }else{
                llama=None;
                if let Some(runtime)=_managed_llama.as_mut(){
                    runtime.stop_verified_v1()?;
                }
                _managed_llama=None;
                println!("CONTROLLED_DRAIN_RUNTIME_OFFLINE=PASS");
                controlled_held_heartbeat_v1(&base_heartbeat)
            };
            cleared.current_task_ids.clear();
            let sent=send_heartbeat(&http,&auth_client,&mut auth,&cleared).is_ok();
            println!("CONTROLLED_FINAL_HEARTBEAT_SENT={sent}");
            last_idle_heartbeat=Instant::now();
            if single_task_mode_v1||!controlled_local_running_v1(&stop){
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        }

        auth = read_auth()?;

        let mut clear_v1 =
            ProductionHeartbeatV1::from_node_state(
                &state,
                env!("CARGO_PKG_VERSION"),
                "laptop",
                &[],
            );

        if let Some(selected_model_v1) =
            active_selected_model.as_deref()
        {
            apply_active_model_heartbeat_v1(
                &mut clear_v1,
                &state,
                selected_model_v1,
            )?;

            clear_v1.runtime_acceleration =
                runtime_acceleration.clone();
        }

        clear_v1.concurrency_limit =
            operational_limit_v1;

        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if queued_claimed_tasks_v1.is_empty()
            && mac_pressure_192.poll().held()
        {
            clear_v1 = controlled_held_heartbeat_v1(&clear_v1);
            mac_held = true;
        }

        match send_heartbeat(
            &http,
            &auth_client,
            &mut auth,
            &clear_v1,
        ) {
            Ok(status_v1) => {
                println!(
                    "CLEAR_HEARTBEAT_HTTP_STATUS={status_v1}"
                );
                println!("CURRENT_TASK_CLEARED=true");
            }

            Err(_) => {
                println!("CURRENT_TASK_CLEARED=false");
            }
        }

        println!("TASK_LIFECYCLE_COMPLETE=true");
        println!("PRIVATE_KEY_PRINTED=false");
        println!("PRIVATE_KEY_PERSISTED=false");

        if single_task_mode_v1 {
            println!("SINGLE_TASK_MODE=true");
            println!("SINGLE_TASK_COMPLETE=true");
            println!("GET_JOBS_AFTER_COMPLETION=false");
            return Ok(());
        }

        last_idle_heartbeat = Instant::now();
        thread::sleep(Duration::from_millis(100));
    }
}


#[cfg(test)]
mod failure_compatibility_v176_tests {
    use super::*;

    #[test]
    fn diagnostic_failure_preserves_legacy_signed_output() {
        let task: TaskEnvelope = serde_json::from_value(
            json!({"taskId":42,"prompt":"Test"})
        ).unwrap();

        let key = format!("{:064x}",1);
        let hardware = "a".repeat(64);

        let old = failure_payload(
            &task,"test@example.com","worker",
            &hardware,&key,"neural_inference_failed"
        ).unwrap();

        let new = failure_payload_with_diagnostics_v176(
            &task,"test@example.com","worker",
            &hardware,&key,"neural_inference_failed",
            Some(json!({
                "version":"inference-failure-v176",
                "code":"context_capacity_exceeded",
                "promptTokens":2077,
                "contextTokens":1024
            }))
        ).unwrap();

        assert_eq!(
            new["payload"]["aiOutput"],
            r#"{"error":"neural_inference_failed"}"#
        );
        assert_eq!(old["fileHash"],new["fileHash"]);
        assert_eq!(new["payload"]["score"],0);
        assert_eq!(new["payload"]["status"],"error");
        assert_eq!(
            new["payload"]["inferenceFailureV176"]["promptTokens"],
            2077
        );
    }
}

fn effective_output_budget_v176(
    task: &crate::core::task_client::TaskEnvelope,
    adaptive: bool,
) -> Option<u64> {
    if adaptive {
        task.execution_contract.as_ref()
            .and_then(|c| c.output_token_budget)
            .or(task.max_output_tokens)
    } else {
        task.max_output_tokens
    }
}

#[cfg(test)]
mod output_budget_tests_v176 {
    use super::*;
    use serde_json::json;

    #[test]
    fn natural_and_explicit_output_contracts_v176() {
        for (budget, task_max, expected) in [
            (None, None, None),
            (None, Some(300), Some(300)),
            (Some(192), Some(192), Some(192)),
        ] {
            let task = serde_json::from_value(json!({
                "taskId": "test-v176",
                "prompt": "Explain distributed inference.",
                "maxOutputTokens": task_max,
                "executionContract": {
                    "version": "adaptive-execution-v1",
                    "outputTokenBudget": budget,
                    "naturalCompletion": expected.is_none()
                }
            })).unwrap();

            assert_eq!(
                effective_output_budget_v176(&task, true),
                expected
            );
            assert_eq!(
                effective_output_budget_v176(&task, false),
                task_max
            );
        }
    }
}


#[cfg(test)]
mod idle_model_migration_tests_v177 {
    use super::*;
    use crate::core::{model::ModelState, capacity::CapacityStatus,
        signed_model_registry::SignedModelDefinitionV1};

    fn definition() -> SignedModelDefinitionV1 {
        serde_json::from_value(json!({
            "selectedModel":"fixture:7b","artifactId":"fixture-artifact",
            "capability":"Neural-Inference-7B","tier":3,"runtime":"llama.cpp",
            "minRamGb":16,"defaultCtx":null,"defaultMaxTokens":384,
            "allowedMaxTokens":4294967295_u64,"experimental":false,
            "priority":130,"quantization":"Q4_K_M","patterns":["fixture.gguf"],
            "artifacts":[{"artifactRole":"model","filename":"fixture.gguf",
              "downloadUrl":"https://example.invalid/fixture.gguf","sha256":"a".repeat(64)}]
        })).unwrap()
    }

    fn certified() -> ModelState {
        ModelState {
        native_fit_v1:None, selected_model:"fixture:7b".into(), model_id:"fixture-artifact".into(),
            capability:"Neural-Inference-7B".into(), tier:3, runtime:"llama.cpp".into(),
            acceleration:"metal".into(), status:"ready".into(),
            capacity_status:CapacityStatus::Certified, certified_concurrency:Some(1) }
    }

    #[test]
    fn registry_priority_changes_preserve_existing_certificate_v177() {
        let old = definition();
        let mut new = old.clone();
        new.priority = 110;
        assert!(compatible_registry_refresh_v177(&[old.clone()], &[new.clone()], &[certified()]));
        new.artifacts[0].sha256 = "b".repeat(64);
        assert!(!compatible_registry_refresh_v177(&[old.clone()], &[new], &[certified()]));
        assert!(!compatible_registry_refresh_v177(&[old], &[], &[certified()]));
    }

    #[test]
    fn runtime_definition_changes_require_recertification_v177() {
        let old = definition();
        let mut new = old.clone();
        new.allowed_max_tokens = 2048;
        assert!(!compatible_registry_refresh_v177(&[old], &[new], &[certified()]));
    }
}

#[cfg(test)]
mod answer_first_handoff_tests_v1 {
    use super::*;

    fn fixture_task() -> TaskEnvelope {
        serde_json::from_value(json!({
            "taskId":42,
            "prompt":"Explain fold=1",
            "requiredModel":"Neural-Inference-7B",
            "selectedModel":"gemma4:e4b",
            "executionContract":{
                "version":"adaptive-execution-v1",
                "progressReporting":true,
                "absoluteCeilingMs":900000
            },
            "toolContract":{
                "stage":"required",
                "nodeOwnedRetrievalV1":{
                    "version":"node-owned-retrieval-v1",
                    "informationRequirements":["Meaning of fold=1"],
                    "reasoningProfile":"standard",
                    "requestClass":"lookup",
                    "answerShape":"single_fact"
                }
            }
        })).unwrap()
    }

    #[test]
    fn accepted_answer_is_signed_without_second_inference() {
        let task = fixture_task();
        let raw = json!({
            "response":"The offset after the transition is used [1]."
        }).to_string();
        let result = ProductionInferenceResult {
            ai_output:raw.clone(),
            latency_ms:1000,
            input_tokens:500,
            output_tokens:40,
            tokens_per_second:40.0,
            prompt_eval_ms:Some(200),
            generation_ms:Some(800),
            max_tokens:0,
            finish_reason:Some("stop".into()),
            token_count_method:"runtime-reported",
            runtime_telemetry_v176:Default::default(),
        };

        let llama = ProductionLlamaClient::new("http://127.0.0.1:1").unwrap();
        let key = format!("{:064x}",1);
        let hardware = "a".repeat(64);
        let auth = crate::core::production_task_http::LocalAuth {
            provider_email:"test@example.invalid".into(),
            access_token:String::new(),
        };

        let stop = Arc::new(AtomicBool::new(false));
        let payload = build_task_submit_payload(
            &task,&task.prompt,Some(&llama),None,
            &auth.provider_email,"worker",&hardware,&key,
            Some("gemma4:e4b"),Some("Neural-Inference-7B"),
            Some("llama.cpp"),"metal",true,None,
            &auth,"fixture-execution",&stop,None,Some(result),None
        ).unwrap();

        assert_eq!(payload["payload"]["status"],"success");
        assert_eq!(payload["payload"]["aiOutput"].as_str(),Some(raw.as_str()));
        assert_eq!(payload["payload"]["output_tokens"],40);
        assert_eq!(payload["payload"]["signature"].as_str().unwrap().len(),132);
    }

    #[test]
    fn answer_first_preserves_execution_boundaries() {
        let mut task = fixture_task();

        let eligible = |t:&TaskEnvelope| buffered_answer_first_eligible_v1(
            t,Some("gemma4:e4b"),Some("Neural-Inference-7B")
        );

        assert!(eligible(&task));

        task.dynamic_funding_v176 = Some(json!({"protocol":"dynamic-funding-v176"}));
        assert!(!eligible(&task));
        task.dynamic_funding_v176 = None;

        task.execution_contract.as_mut().unwrap().progress_reporting = Some(false);
        assert!(!eligible(&task));
    }
}

#[cfg(test)]
mod controlled_maintenance_monitor_tests_v1{
    use super::*;

    #[test]
    fn revoked_grant_cancels_and_joins_owned_worker(){
        let joined=Arc::new(AtomicBool::new(false));
        let worker_joined=joined.clone();
        let mut renewals=0;
        let result=monitor_maintenance_job_v1(
            Duration::from_millis(5),
            ||true,
            ||{
                renewals+=1;
                if renewals==1{Ok(())}
                else{Err("fixture_grant_revoked".into())}
            },
            move |cancel|{
                while !cancel.load(Ordering::Acquire){
                    thread::sleep(Duration::from_millis(2));
                }
                worker_joined.store(true,Ordering::Release);
                Ok(())
            });
        assert_eq!(result.unwrap_err(),"fixture_grant_revoked");
        assert!(joined.load(Ordering::Acquire));
    }

    #[test]
    fn local_stop_prevents_maintenance_start(){
        let result=monitor_maintenance_job_v1(
            Duration::from_secs(1),||false,||Ok(()),
            |_|Ok(1u32));
        assert_eq!(result.unwrap_err(),"maintenance_local_stop");
    }
}
