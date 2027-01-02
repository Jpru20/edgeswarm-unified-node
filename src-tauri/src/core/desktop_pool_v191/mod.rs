use super::*;
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize as Count;
mod fit;
mod platform;
mod service;
use fit::{Candidate, Permit, Resources, MAX_LANES, MAX_TOTAL};
pub(super) use service::serve;
mod joint;

// Only known local reason codes are safe to record. Never print HTTP bodies or user data.
fn running(stop: &AtomicBool) -> bool {
    super::controlled_local_running_v1(stop)
}
fn diagnostic(reason: &str) -> &str {
    match reason {
        "pool_runtime_mismatch"
        | "pool_no_slots"
        | "pool_unsigned"
        | "pool_model"
        | "pool_resource_pressure"
        | "pool_telemetry"
        | "pool_slot_shortfall"
        | "model_migration_target_not_certified"
        | "model_migration_artifact_hash_mismatch"
        | "native_fit_certificate_identity_mismatch"
        | "controlled_runtime_certificate_missing"
        | "joint_http_client"
        | "joint_slots"
        | "joint_shape"
        | "joint_layout"
        | "joint_slot_id"
        | "joint_context"
        | "joint_slot_busy"
        | "joint_pack_changed"
        | "joint_cancelled"
        | "joint_request"
        | "joint_empty"
        | "joint_quality"
        | "joint_usage"
        | "joint_not_idle"
        | "joint_panic"
        | "joint_pool_unverified" => reason,
        _ => "other",
    }
}

struct Lane {
    spec: Candidate,
    port: u16,
    context: u32,
    slots: usize,
    limit: u16,
    path: std::path::PathBuf,
    layout: Vec<(u64, u32)>,
    runtime: ManagedRuntimeV1,
    client: ProductionLlamaClient,
    used: Arc<Count>,
    sha: String,
}
type Args = (
    Option<ProductionLlamaClient>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);
pub(super) struct Dispatch {
    lanes: Vec<Lane>,
    held: HashMap<String, (usize, Permit)>,
    corrections: HashMap<String, usize>,
    evidence: Value,
    paused: bool,
    deterministic: std::collections::BTreeSet<String>,
}
fn candidates(state: &NodeState, h: &ProductionHeartbeatV1) -> Vec<Candidate> {
    let Some(primary) = h.model_id.as_deref() else {
        return vec![];
    };
    let Some(registry) = crate::core::signed_model_registry::active_or_cached_model_registry_v171()
    else {
        return vec![];
    };
    let mut xs = vec![];
    for m in &state.models {
        let id = m.selected_model.as_str();
        if m.status != "ready"
            || m.runtime != "llama.cpp"
            || m.capacity_status != crate::core::capacity::CapacityStatus::Certified
            || !h.models_available.iter().any(|s| s == id)
            || !fit::allowed(id, &m.capability)
            || m.acceleration != h.runtime_acceleration
        {
            continue;
        }
        let Some(d) = crate::core::signed_model_registry::signed_model_definition_v171(id) else {
            continue;
        };
        if !crate::core::model_provisioning::idle_text_definition_allowed_v1(
            &d,
            &registry,
            state.hardware.total_memory_bytes,
        ) || d.artifacts.len() != 1
            || d.runtime != "llama.cpp"
            || d.capability != m.capability
            || d.artifact_id != m.model_id
            || d.artifacts.iter().any(|a| a.artifact_role != "model")
        {
            continue;
        }
        let Ok(path) = resolve_active_model_path_v1(id) else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if !meta.is_file()
            || state
                .models
                .iter()
                .filter(|x| x.selected_model == id)
                .count()
                != 1
        {
            continue;
        }
        xs.push(Candidate {
            id: id.to_owned(),
            cap: m.capability.clone(),
            certified: m.certified_concurrency.unwrap_or(0),
            size: meta.len().div_ceil(1048576),
            accel: m.acceleration.clone(),
        });
    }
    fit::order(xs, primary)
}
// Never change cached certificates, model files or a controlled selection.
// Restrict the in-memory session inventory as well as the heartbeat so an
// unavailable larger model cannot be advertised while recovering.
pub(super) fn recover_single(
    state: &mut NodeState,
    h: &mut ProductionHeartbeatV1,
) -> Result<(), String> {
    if env::var("EDGESWARM_RESIDENT_PROFILE").ok().as_deref() != Some("auto")
        || h.runtime.as_deref() != Some("llama.cpp")
        || h.metadata.company_model_v1.ready
        || h.metadata.lora_training_v1.enabled
        || !h.current_task_ids.is_empty()
        || env::var_os("EDGESWARM_LLAMA_BASE_URL").is_some()
        || crate::core::company_model_http::company_model_node_enabled_v1()
    {
        return Ok(());
    }
    let xs = candidates(state, h);
    // One candidate has no alternative. Keep the existing single-model
    // service and certificate without consulting multi-model telemetry.
    if xs.len() < 2 {
        return Ok(());
    }
    let Some(b) = Resources::read(&h.runtime_acceleration) else {
        return Ok(());
    };
    for c in fit::smaller(&xs, b) {
        let Ok((cfg, acc)) = verified_idle_runtime_config_v177(state, &c.id) else {
            continue;
        };
        if acc != c.accel || cfg.lora_adapter_path.is_some() || cfg.vision_projector_path.is_some()
        {
            continue;
        }
        state.models.retain(|m| m.selected_model == c.id);
        *h =
            ProductionHeartbeatV1::from_node_state(state, env!("CARGO_PKG_VERSION"), "laptop", &[]);
        apply_active_model_heartbeat_v1(h, state, &c.id)?;
        println!("RESIDENT_RECOVERY_MODEL={}", c.id);
        break;
    }
    Ok(())
}
fn launch(
    state: &NodeState,
    c: Candidate,
    port: u16,
    limit: u16,
    stop: &AtomicBool,
) -> Result<Lane, String> {
    let (mut cfg, acc) = verified_idle_runtime_config_v177(state, &c.id)?;
    if acc != c.accel || cfg.lora_adapter_path.is_some() || cfg.vision_projector_path.is_some() {
        return Err("pool_runtime_mismatch".into());
    }
    cfg.port = port;
    let (runtime, client) =
        start_certified_controlled_runtime_v1(state, &c.id, &cfg, &acc, c.certified, || {
            if !running(stop) {
                Err("cancelled".into())
            } else {
                Ok(())
            }
        })?;
    let layout = crate::runtime::context_planner_v1::probe_slot_layout_v1(
        runtime.base_url(),
        &cfg.model_path,
    )?;
    let context = layout.iter().map(|s| s.1).min().ok_or("pool_no_slots")?;
    let d = crate::core::signed_model_registry::signed_model_definition_v171(&c.id)
        .ok_or("pool_unsigned")?;
    let sha = d
        .artifacts
        .iter()
        .find(|a| a.artifact_role == "model")
        .ok_or("pool_model")?
        .sha256
        .clone();
    if layout.len() < usize::from(c.certified) {
        return Err("pool_slot_shortfall".into());
    }
    if !Resources::read(&acc).ok_or("pool_telemetry")?.safe(false) {
        return Err("pool_resource_pressure".into());
    }
    Ok(Lane {
        spec: c,
        port,
        context,
        slots: layout.len(),
        path: cfg.model_path.clone(),
        layout,
        limit,
        runtime,
        client,
        sha,
        used: Arc::new(Count::new(0)),
    })
}
fn exact(t: &TaskEnvelope) -> Result<Option<(&str, &str)>, String> {
    if t.node_control_v1.is_some() || t.company_model.is_some() || t.vision_input.is_some() {
        return Err("resident_incompatible_contract".into());
    }
    let req = t.required_model.as_deref().unwrap_or("");
    let id = t.selected_model.as_deref().unwrap_or("");
    if matches!(
        req,
        "Exact-Extraction" | "Distributed-Compute" | "Data-Scraper"
    ) {
        if id.is_empty() || id == "tier:auto" || id.starts_with("edgeswarm-deterministic-") {
            return Ok(None);
        }
        return Err("resident_deterministic_mismatch".into());
    }
    if !fit::allowed(id, req) {
        return Err("resident_model_or_capability_mismatch".into());
    }
    Ok(Some((id, req)))
}
impl Dispatch {
    pub(super) fn primary(&self) -> &str {
        &self.lanes[0].spec.id
    }
    pub(super) fn limit(&self) -> u16 {
        self.lanes.iter().map(|l| l.limit).sum()
    }
    pub(super) fn open(
        state: &NodeState,
        h: &ProductionHeartbeatV1,
        stop: &AtomicBool,
    ) -> Result<Option<Self>, String> {
        // This setting permits a local benchmark only. No polling until authenticated
        // server approval of the exact profile, build and fresh attestation.
        if env::var("EDGESWARM_RESIDENT_PROFILE").ok().as_deref() != Some("auto")
            || !cfg!(any(
                all(windows, target_arch = "x86_64"),
                all(target_os = "macos", target_arch = "aarch64")
            ))
            || !running(stop)
            || h.status != "online"
            || h.model_status != "ready"
            || h.runtime.as_deref() != Some("llama.cpp")
            || h.metadata.runtime_sha256.is_none()
            || h.platform != std::env::consts::OS
            || h.app_version != "1.9.2"
            || h.hardware_id != state.hardware_identity.hardware_id
            || crate::core::controlled_execution_v1::enabled()
            || h.metadata.company_model_v1.ready
            || h.metadata.lora_training_v1.enabled
            || crate::core::company_model_http::company_model_node_enabled_v1()
            || env::var_os("EDGESWARM_LLAMA_BASE_URL").is_some()
            || env::var("EDGESWARM_SINGLE_TASK")
                .ok()
                .is_some_and(|v| v.trim() == "1")
            || !h.current_task_ids.is_empty()
            || crate::core::production_task_http::api_base() != "https://api.edgeswarm.io"
        {
            println!("RESIDENT_GUARD=profile_or_session");
            return Ok(None);
        }
        let choices = candidates(state, h);
        println!("RESIDENT_CANDIDATES={}", choices.len());
        if choices.len() < 2 {
            return Ok(None);
        }
        let mut lanes: Vec<Lane> = Vec::new();
        let mut remaining = MAX_TOTAL;
        for c in choices {
            if !running(stop) {
                return Err("cancelled".into());
            }
            if remaining == 0 || lanes.len() == MAX_LANES {
                break;
            }
            if lanes.iter().any(|e| e.spec.cap == c.cap) {
                continue;
            }
            let Some(b) = Resources::read(&c.accel) else {
                println!("RESIDENT_GUARD=telemetry model={}", c.id);
                break;
            };
            let resident_mib = lanes.iter().fold(0u64, |sum, lane| {
                sum.saturating_add(lane.spec.estimate_mib())
            });
            if !b.fits_after(&c, resident_mib) {
                println!(
                    "RESIDENT_GUARD=fit model={} ram_mib={} free_mib={} temp_c={} cpus={}",
                    c.id, b.ram, b.free, b.heat, b.cpus
                );
                if lanes.is_empty() {
                    return Ok(None);
                }
                continue;
            }
            if c.accel == "cpu" && lanes.is_empty() {
                remaining = (b.cpus / 2).min(MAX_TOTAL as usize) as u16;
            }
            if remaining == 0 {
                break;
            }
            let limit = c.certified.min(remaining);
            let port = [18081, 18092, 18093][lanes.len()];
            match launch(state, c, port, limit, stop) {
                Ok(l) => {
                    println!("RESIDENT_PORT_READY={port}");
                    lanes.push(l);
                    remaining -= limit;
                }
                Err(e) => {
                    println!("RESIDENT_LAUNCH_ERROR={} port={port}", diagnostic(&e));
                    if lanes.is_empty() {
                        return Ok(None);
                    }
                    println!("RESIDENT_EXTRA_MODEL_SKIPPED=true");
                }
            }
        }
        if lanes.len() < 2 {
            return Ok(None);
        }
        println!("RESIDENT_JOINT_START={}", lanes.len());
        let evidence = match joint::qualify(&mut lanes, stop) {
            Ok(ev) => ev,
            Err(_) if !running(stop) => return Err("cancelled".into()),
            Err(e) => {
                println!("RESIDENT_JOINT_ERROR={}", diagnostic(&e));
                println!("JOINT_QUALIFICATION_FAILED=single_model");
                return Ok(None);
            }
        };
        println!("JOINT_QUALIFICATION_PASS=true");
        Ok(Some(Self {
            lanes,
            evidence,
            paused: false,
            deterministic: Default::default(),
            held: HashMap::new(),
            corrections: HashMap::new(),
        }))
    }
    fn ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .held
            .keys()
            .chain(self.deterministic.iter())
            .cloned()
            .collect();
        ids.sort();
        ids
    }
    fn total_used(&self) -> usize {
        self.held.len() + self.deterministic.len()
    }
    pub(super) fn acquire(&mut self, state: &NodeState, t: &TaskEnvelope) -> Result<(), String> {
        let key = t.task_id_text();
        if key.is_empty() {
            return Err("resident_missing_task".into());
        }
        if self.paused {
            return Err("resident_paused".into());
        }
        if self.held.contains_key(&key) || self.deterministic.contains(&key) {
            return Err("resident_duplicate".into());
        }
        if self.total_used() >= self.limit() as usize {
            return Err("model_busy".into());
        }
        let prior = self.corrections.get(&key);
        let Some((id, cap)) = exact(t)? else {
            if prior.is_some() {
                return Err("resident_correction_mismatch".into());
            }
            self.deterministic.insert(key);
            return Ok(());
        };
        let idx = self
            .lanes
            .iter()
            .position(|l| l.spec.id == id && l.spec.cap == cap)
            .ok_or("model_not_resident")?;
        if prior.is_some_and(|&n| n != idx) {
            return Err("resident_correction_mismatch".into());
        }
        let lane = &self.lanes[idx];
        let verified = crate::core::execution_model::certified_model_for_task(state, t, None)?
            .ok_or("resident_cert_missing")?;
        if verified.selected_model != id
            || verified.capability != cap
            || verified.runtime != "llama.cpp"
            || !state.models.iter().any(|m| {
                m.selected_model == id
                    && m.certified_concurrency == Some(lane.spec.certified)
                    && m.capacity_status == crate::core::capacity::CapacityStatus::Certified
                    && m.acceleration == lane.spec.accel
            })
        {
            return Err("resident_certificate_changed".into());
        }
        let permit = fit::reserve(&lane.used, lane.limit)?;
        lane.client.health_check()?;
        self.corrections.remove(&key);
        self.held.insert(key, (idx, permit));
        Ok(())
    }
    pub(super) fn args(&self, t: &TaskEnvelope) -> Result<Args, String> {
        let Some((id, cap)) = exact(t)? else {
            return Ok((None, None, None, None, "cpu".into()));
        };
        let idx = self
            .held
            .get(&t.task_id_text())
            .ok_or("resident_task_unbound")?
            .0;
        let l = &self.lanes[idx];
        if l.spec.id != id || l.spec.cap != cap {
            return Err("resident_route_changed".into());
        }
        Ok((
            Some(l.client.clone()),
            Some(id.into()),
            Some(cap.into()),
            Some("llama.cpp".into()),
            l.spec.accel.clone(),
        ))
    }
    pub(super) fn finish(&mut self, task: &str, correction: bool) {
        self.deterministic.remove(task);
        if let Some((idx, _permit)) = self.held.remove(task) {
            if correction {
                self.corrections.insert(task.to_owned(), idx);
            }
        }
    }
    pub(super) fn snapshot(
        &mut self,
        h: &mut ProductionHeartbeatV1,
        hold: bool,
    ) -> Result<(), String> {
        if self.total_used() > self.limit() as usize {
            return Err("pool_overbooked".into());
        }
        h.current_task_ids = self.ids();
        let reg = crate::core::signed_model_registry::active_or_cached_model_registry_v171()
            .ok_or("pool_registry_missing")?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "pool_clock")?
            .as_secs();
        if now >= reg.payload.expires_at_unix {
            return Err("pool_registry_expired".into());
        }
        self.paused =
            !Resources::read(&self.lanes[0].spec.accel).is_some_and(|r| r.safe(self.paused));
        let paused = self.paused || hold;
        let mut rows = Vec::new();
        for (i, l) in self.lanes.iter_mut().enumerate() {
            if l.runtime.observed_exit_v1()?.is_some() {
                return Err("pool_child_exited".into());
            }
            let def = reg
                .payload
                .models
                .iter()
                .find(|m| m.selected_model == l.spec.id)
                .ok_or("pool_definition_withdrawn")?;
            if def.capability != l.spec.cap
                || def.runtime != "llama.cpp"
                || def.artifacts.len() != 1
                || def.artifacts[0].sha256 != l.sha
                || def.artifacts[0].artifact_role != "model"
                || !h.metadata.model_capacity_v1.iter().any(|m| {
                    m.selected_model == l.spec.id
                        && m.model_id == def.artifact_id
                        && m.certified_concurrency == Some(l.spec.certified)
                        && m.capability == l.spec.cap
                })
            {
                return Err("pool_signed_model_changed".into());
            }
            if crate::runtime::context_planner_v1::probe_slot_layout_v1(
                l.runtime.base_url(),
                &l.path,
            )? != l.layout
            {
                return Err("pool_layout_changed".into());
            }
            let mut probe = h.clone();
            probe.model_id = Some(l.spec.id.clone());
            probe.model_capability = Some(l.spec.cap.clone());
            probe.concurrency_limit = l.spec.certified;
            let mut row = crate::core::dynamic_funding_v176::measured_at_v191(&probe, l.port)
                .ok_or("pool_context_unverified")?;
            let used = l.used.load(Ordering::Acquire);
            if row["contextWindowTokens"].as_u64() != Some(u64::from(l.context))
                || row["slotCount"].as_u64() != Some(l.slots as u64)
                || row["artifactSha256"].as_str() != Some(l.sha.as_str())
                || used > l.limit as usize
                || self.held.values().filter(|v| v.0 == i).count() != used
            {
                return Err("pool_identity_or_capacity".into());
            }
            row["capability"] = json!(l.spec.cap);
            row["assignmentLimit"] = json!(l.limit);
            row["inFlight"] = json!(used);
            row["busy"] = json!(paused || used == l.limit as usize);
            rows.push(row);
        }
        h.models_available
            .retain(|s| self.lanes.iter().any(|l| l.spec.id == *s));
        h.metadata
            .model_capacity_v1
            .retain(|m| self.lanes.iter().any(|l| l.spec.id == m.selected_model));
        h.eligible_model_capabilities
            .retain(|s| self.lanes.iter().any(|l| l.spec.cap == *s));
        h.capabilities.retain(|s| {
            !(s.starts_with("Neural-Inference") || s.starts_with("Vision-Inference"))
                || self.lanes.iter().any(|l| l.spec.cap == *s)
        });
        let n = self.lanes.len();
        if h.model_id.as_deref() != Some(self.primary())
            || h.models_available.len() != n
            || h.metadata.model_capacity_v1.len() != n
            || h.eligible_model_capabilities.len() != n
            || !self.lanes.iter().all(|l| {
                h.models_available.contains(&l.spec.id)
                    && h.eligible_model_capabilities.contains(&l.spec.cap)
            })
        {
            return Err("pool_heartbeat_identity".into());
        }
        h.concurrency_limit = self.lanes[0].spec.certified;
        h.metadata.resident_pool_v1 = Some(
            json!({"version":"resident-pool-v3","sharedLimit":self.limit(),
            "paused":paused,"challenge":uuid::Uuid::new_v4().to_string(),"models":rows,"joint":self.evidence}),
        );
        Ok(())
    }
}
#[test]
fn exact_model_contract() {
    let mut t: TaskEnvelope = serde_json::from_value(json!({"taskId":8})).unwrap();
    t.selected_model = Some("qwen2.5-coder:14b".into());
    t.required_model = Some("Neural-Inference-14B".into());
    assert!(exact(&t).unwrap().is_some());
    t.required_model = Some("Neural-Inference-30B".into());
    assert!(exact(&t).is_err());
    t.selected_model = Some("tier:auto".into());
    assert!(exact(&t).is_err());
    t.required_model = Some("Exact-Extraction".into());
    assert!(exact(&t).unwrap().is_none());
}
