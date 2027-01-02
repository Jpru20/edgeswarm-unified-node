pub mod auth_client;
pub mod auth_login_client;
pub mod auth_login_contract;
pub mod auth_session;
pub mod backend_client;
pub mod capacity;
pub mod capacity_policy;
pub mod capacity_store;
pub mod capacity_test_control;
pub mod certificate_match;
pub mod certification_progress;
pub mod certification_runner;
pub mod certification_workload;
pub mod desired_state;
pub mod generation_policy;
pub mod hardware;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod mac_memory192;
pub mod hardware_identity;
pub mod heartbeat;
pub mod identity;
pub mod company_model;
pub mod company_model_http;
pub mod lora_training;
pub mod model;
pub mod model_discovery;
pub mod model_fingerprint;
pub mod model_provisioning;
pub mod training_runtime_provisioning_v1;
pub mod model_registry;
pub mod signed_model_registry;
pub mod node_service;
pub mod node_status_bridge;
pub mod per_model_state;
pub mod platform;
pub mod production_config;
pub mod production_heartbeat;
pub mod production_heartbeat_client;
pub mod production_inference;
pub(crate) mod controlled_runtime_http_v1;
pub(crate) mod cancel_directive_v1;
pub(crate) mod controlled_result_outbox_v1;
#[cfg(feature="dev-tools")]
pub mod controlled_crash_probe_v1;
pub mod swarm_selected_context_v1;
pub mod swarm_compact_transport_v1;
pub mod swarm_token_context_v1;
pub mod production_prompt;
pub mod production_task_http;
pub(crate) mod dynamic_funding_v176;
#[cfg(target_os = "linux")]
pub(crate) mod linux_update_v181;
#[cfg(target_os = "windows")]
pub(crate) mod windows_model_retirement_v177;
#[cfg(target_os = "macos")]
pub(crate) mod macos_model_retirement_v177;
pub mod real_capacity_certification;
pub mod result_signing;
pub mod start_credential_policy;
pub mod task_client;
pub mod task_state;
pub mod wallet_account;
pub mod wallet_bootstrap;
pub mod wallet_client;
pub mod wallet_identity;
pub mod wallet_public_identity;
pub mod wallet_vault;
pub mod web_retrieval_tool_v1;
pub(crate) mod web_passage_selection_v176;
pub mod vision_transport_v1;
pub mod vision_asset_fetch_v1;
pub mod vision_certification_v1;
pub mod workload_validator;

#[cfg(target_os = "macos")]
pub mod macos_supervisor_agent;
pub mod windows_restart_credential;
pub mod windows_supervisor_task;

use crate::adapters;
use capacity::CapacityState;
use hardware::{AccelerationInfo, HardwareInfo};
use hardware_identity::HardwareIdentity;
use identity::NodeIdentity;
use model::ModelState;
use platform::PlatformInfo;
use serde::Serialize;
use task_state::TaskState;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeState {
    pub identity: NodeIdentity,
    pub hardware_identity: HardwareIdentity,
    pub platform: PlatformInfo,
    pub hardware: HardwareInfo,
    pub acceleration: AccelerationInfo,
    pub models: Vec<ModelState>,
    pub tasks: TaskState,
    pub capacity: CapacityState,
}

impl NodeState {
    pub fn detect() -> Self {
        let identity_path = adapters::identity_file_path();
        let identity = NodeIdentity::load_or_create(&identity_path)
            .expect("failed to initialize persistent EdgeSwarm identity");

        let hardware_identity =
            HardwareIdentity::detect().expect("failed to initialize EdgeSwarm hardware identity");

        let platform = PlatformInfo::detect();
        let hardware = HardwareInfo::detect();
        let acceleration = adapters::detect_acceleration();

        let (models, capacity) = match (
            crate::runtime::llama_process::resolve_model_root_v1(),
            crate::runtime::llama_process::resolve_llama_server_path_v1(),
        ) {
            (Ok(model_root), Ok(runtime_path)) => {
                // LINUX_V174_RUNTIME_CERTIFICATE_ACCELERATION_FIX
                // Match capacity certificates to the selected runtime,
                // while retaining physical GPU detection for hardware reporting.
                #[cfg(any(target_os = "linux", windows, all(target_os="macos",target_arch="aarch64")))]
                let certificate_acceleration =
                    crate::runtime::llama_process::LlamaProcessConfig::for_model(
                        model_root.as_path()
                    )
                    .map(|mut config| {
                        config.executable = runtime_path.clone();
                        crate::runtime::llama_process::
                            runtime_acceleration_for_config_v1(&config)
                    })
                    .unwrap_or_else(|_| "unavailable".to_string());

                #[cfg(not(any(target_os = "linux", windows, all(target_os="macos",target_arch="aarch64"))))]
                let certificate_acceleration = acceleration.backend.clone();

                match per_model_state::resolve_per_model_states(
                    &model_root,
                    &runtime_path,
                    &identity.installation_id,
                    &certificate_acceleration,
                ) {
                    Ok(states) => {
                        let models: Vec<ModelState> = states.iter().map(ModelState::from).collect();

                        let certified: Vec<_> = states
                            .iter()
                            .filter(|state| {
                                state.capacity_status == capacity::CapacityStatus::Certified
                            })
                            .collect();

                        let capacity = if certified.is_empty() {
                            let revalidation_required = states.iter().any(|state| {
                                state.capacity_status
                                    == capacity::CapacityStatus::RevalidationRequired
                            });

                            CapacityState {
                                status: if revalidation_required {
                                    capacity::CapacityStatus::RevalidationRequired
                                } else {
                                    capacity::CapacityStatus::Uncertified
                                },
                                ..CapacityState::default()
                            }
                        } else {
                            let conservative_concurrency = certified
                                .iter()
                                .filter_map(|state| state.certified_concurrency)
                                .min()
                                .unwrap_or(1)
                                .max(1);

                            CapacityState {
                                certified_concurrency: conservative_concurrency,
                                burst_concurrency: None,
                                status: capacity::CapacityStatus::Certified,
                                baseline_tokens_per_second: None,
                                certified_tokens_per_second: None,
                                certificates: Vec::new(),
                            }
                        };

                        (models, capacity)
                    }

                    Err(_) => (Vec::new(), CapacityState::default()),
                }
            }

            _ => (Vec::new(), CapacityState::default()),
        };

        Self {
            identity,
            hardware_identity,
            platform,
            hardware,
            acceleration,
            models,
            tasks: TaskState::default(),
            capacity,
        }
    }
}

pub mod deterministic_executor;
pub mod execution_model;
pub mod power_guard;
pub mod node_evidence_decision_v1;
pub mod node_evidence_inventory_v1;
pub mod node_local_collection_v1;

// Isolated node-control policy; no live control transport or worker integration.
pub mod node_control_v1;

pub mod node_control_wire_v1;
pub mod idle_provisioning_v1;

pub mod node_control_client_v1;
#[cfg(any(test, feature = "dev-tools"))]
pub mod attempt_cancellation_v1;

pub mod controlled_attempt_transport_v1;
pub mod controlled_execution_v1;
