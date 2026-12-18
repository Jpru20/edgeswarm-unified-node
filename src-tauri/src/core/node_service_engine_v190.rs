use super::*;
use crate::{
    core::{
        capacity::CapacityStatus,
        model::ModelState,
        model_provisioning::ModelRecommendationV1,
        signed_model_registry::VerifiedSignedModelRegistryV1,
    },
    runtime::engine_profile_v190::EngineProfileV190,
};

pub(super) fn identity(
    profile:&EngineProfileV190,state:&NodeState,
)->Result<String,String>{
    let raw=serde_json::to_vec(&json!({
        "hardwareId":state.hardware_identity.hardware_id,
        "profile":profile,
        "threads":threads(state),
        "slots":1
    })).map_err(|_|"engine_activation_identity_failed")?;
    Ok(crate::core::node_control_wire_v1::digest(&raw))
}

fn threads(state:&NodeState)->u32{
    (state.hardware.logical_cpu_count as u32).clamp(1,12)
}

pub(super) fn recommendation(profile:&EngineProfileV190)->ModelRecommendationV1{
    ModelRecommendationV1{
        model_id:profile.selected_model.clone(),
        capability:Some(profile.capability.clone()),
        runtime:profile.engine.clone(),
        level:u64::from(profile.tier_v190().unwrap_or(0)),
        should_download:false,
        download_blocked:false,
        files:Vec::new(),
    }
}

pub(super) fn profile<'a>(
    registry:&'a VerifiedSignedModelRegistryV1,id:&str,
)->Option<&'a EngineProfileV190>{
    registry.payload.engine_profiles_v190.iter()
        .find(|p|p.selected_model==id && p.for_this_host())
}

pub(super) fn activate(
    state:&NodeState,
    signed:&VerifiedSignedModelRegistryV1,
    rec:&ModelRecommendationV1,
    cancel:Arc<AtomicBool>,
)->Result<ControlledRefreshActivationV1,String>{
    use crate::core::{model_provisioning as provisioning,
        signed_model_registry as registry};
    let p=provisioning::approved_engine_profile_v190(rec,signed)?;
    p.require_production_v190()?;

    let port=std::net::TcpListener::bind(("127.0.0.1",0))
        .and_then(|l|l.local_addr())
        .map_err(|_|"engine_local_port_unavailable")?.port();

    let runtime=ManagedRuntimeV1::start_approved_engine_v190(
        rec,signed,port,threads(state),cancel.as_ref())?;
    if runtime.engine_v190()!=p.validate()?{
        return Err("engine_activated_identity_mismatch".into());
    }
    let local=ProductionLlamaClient::new_owned_v190(&runtime)?;
    local.health_check()?;

    let fresh=registry::fetch_signed_model_registry_v171()?;
    if fresh.payload.issued_at_unix<signed.payload.issued_at_unix
        ||profile(&fresh,&p.selected_model)!=Some(p)
        ||cancel.load(Ordering::Acquire){
        return Err("engine_approval_changed_during_activation".into());
    }
    registry::install_verified_model_registry_v171(fresh);

    let mut next=state.clone();
    next.models.retain(|m|m.runtime=="llama.cpp");
    let acceleration=p.acceleration.clone()
        .ok_or("engine_acceleration_missing")?;
    next.models.push(ModelState{
        selected_model:p.selected_model.clone(),
        model_id:p.artifact_id.clone(),
        capability:p.capability.clone(),
        tier:p.tier_v190()?,
        runtime:p.engine.clone(),
        acceleration:acceleration.clone(),
        status:"ready".into(),
        capacity_status:CapacityStatus::Certified,
        certified_concurrency:Some(1),
        native_fit_v1:None,
    });
    let mut heartbeat=ProductionHeartbeatV1::from_node_state(
        &next,env!("CARGO_PKG_VERSION"),"laptop",&[]);
    apply_active_model_heartbeat_v1(&mut heartbeat,&next,&p.selected_model)?;
    restrict_heartbeat(&mut heartbeat,p)?;

    Ok(ControlledRefreshActivationV1{
        state:next,selected:p.selected_model.clone(),acceleration,
        limit:1,heartbeat,runtime,local,
    })
}

pub(super) fn restrict_heartbeat(
    h:&mut ProductionHeartbeatV1,p:&EngineProfileV190,
)->Result<(),String>{
    p.require_production_v190()?;
    h.model_size_gb=Some(p.model_files.iter()
        .map(|f|f.bytes as f64).sum::<f64>()/1073741824.0);
    h.capabilities=vec![p.capability.clone()];
    h.eligible_model_capabilities=h.capabilities.clone();
    if p.engine=="gizinfer"{
        if p.platform=="linux"{h.capabilities.extend(["Web-Retrieval-Tool-V1".into(),"Web-Retrieval-Node-Owned-V1".into()]);}
        let model=p.model_files.iter().find(|f|f.path=="model/model.safetensors").ok_or("engine_model_artifact_missing")?;
        let runtime=p.runtime_files.iter().find(|f|f.path==p.launcher()).ok_or("engine_runtime_artifact_missing")?;
        h.metadata.runtime_context_v176=Some(json!({
            "version":"managed-engine-context-v190","profileId":p.profile_id,
            "modelId":p.selected_model,"modelArtifactId":p.artifact_id,
            "artifactSha256":model.sha256,"engineRuntimeSha256":runtime.sha256,
            "runtimeSha256":h.metadata.runtime_sha256.as_ref().ok_or("engine_release_hash_missing")?,
            "contextWindowTokens":p.context_tokens,"slotCount":1,"certifiedContextEvidence":false
        }));
    }
    h.models_available=vec![p.selected_model.clone()];
    h.metadata.model_capacity_v1.retain(|m|
        m.selected_model==p.selected_model);
    h.metadata.dynamic_funding_v176=None;
    h.metadata.company_model_v1.ready=false;
    h.metadata.lora_training_v1.enabled=false;
    h.concurrency_limit=1;
    Ok(())
}

pub(super) fn refresh(
    m:&mut ControlledModelMaintenanceV1<'_>,
    journal:&crate::core::idle_provisioning_v1::JournalStore,
    state:&NodeState,current:&str,
    managed:&mut Option<ManagedRuntimeV1>,
    local:&mut Option<ProductionLlamaClient>,
    signed:&VerifiedSignedModelRegistryV1,
    rec:&ModelRecommendationV1,
)->Result<ControlledRefreshActivationV1,String>{
    use crate::core::{model_provisioning as provisioning,
        idle_provisioning_v1::{Record,Stage},node_control_v1::Operation};
    let p=provisioning::approved_engine_profile_v190(rec,signed)?;
    p.require_production_v190()?;
    // Reject unsupported or unavailable Windows cards before stopping the
    // certified fallback. Re-check free memory after the old server exits.
    #[cfg(windows)]
    if !p.for_this_host(){return Err("windows_engine_ineligible".into());}
    let target_identity=identity(p,state)?;

    let prior=m.run(|_|{
        if let Some(old)=profile(signed,current){
            identity(old,state)
        }else{
            let (config,acceleration)=verified_idle_runtime_config_v177(state,current)?;
            controlled_restart_identity_v1(&config,current,&acceleration,
                certified_concurrency_for_model_v1(state,current))
        }
    })?;
    let fresh=m.renew()?;
    let record=Record{
        hardware_id:fresh.snapshot.hardware_id.clone(),
        revision:fresh.snapshot.revision,
        command_id:fresh.snapshot.command_id.clone()
            .ok_or("engine_command_missing")?,
        target_model:p.selected_model.clone(),
        operation:Operation::RefreshModels,
        target_identity:target_identity.clone(),
        prior_identity:Some(prior),
        activation_identity:None,stage:Stage::Started,
    };
    journal.append(record.clone())?;
    m.started()?;
    m.renew()?;
    *local=None;
    if let Some(runtime)=managed.as_mut(){runtime.stop_verified_v1()?;}
    *managed=None;

    m.run(|cancel|provisioning::stage_engine_pack_v190(rec,signed,cancel))?;
    journal.append(record.with_stage(Stage::Verified))?;
    let activated=m.run(|cancel|activate(state,signed,rec,cancel))?;
    journal.append(record.with_stage(Stage::Certified))?;
    m.renew()?;
    journal.append(record.activated(target_identity))?;
    Ok(activated)
}

pub(super) fn recover(
    m:&mut ControlledModelMaintenanceV1<'_>,
    journal:&crate::core::idle_provisioning_v1::JournalStore,
    state:&NodeState,signed:&VerifiedSignedModelRegistryV1,
    selected:&str,record:Option<&crate::core::idle_provisioning_v1::Record>,
    restart:bool,recover_completed:bool,
    managed:&mut Option<ManagedRuntimeV1>,
    local:&mut Option<ProductionLlamaClient>,
)->Result<ControlledRefreshActivationV1,String>{
    use crate::core::{idle_provisioning_v1::{Record,Stage},
        node_control_v1::Operation};
    let p=profile(signed,selected).ok_or("engine_recovery_profile_missing")?;
    p.require_production_v190()?;
    let identity=identity(p,state)?;
    let rec=recommendation(p);
    let maintenance=restart||recover_completed;
    let before=m.renew_start_v190(maintenance)?;

    if !restart{
        let r=record.ok_or("engine_recovery_record_missing")?;
        if r.stage!=Stage::Activated||r.target_model!=selected
            ||r.target_identity!=identity
            ||r.activation_identity.as_deref()!=Some(identity.as_str()){
            return Err("engine_recovery_identity_changed".into());
        }
    }

    let mut command=None;
    if restart{
        let r=Record{
            hardware_id:before.snapshot.hardware_id.clone(),
            revision:before.snapshot.revision,
            command_id:before.snapshot.command_id.clone()
                .ok_or("engine_restart_command_missing")?,
            operation:Operation::RestartWorker,
            target_model:selected.into(),target_identity:identity.clone(),
            prior_identity:Some(identity.clone()),
            activation_identity:None,stage:Stage::Started,
        };
        journal.append(r.clone())?;
        m.started()?;
        command=Some(r);
    }
    *local=None;
    if let Some(runtime)=managed.as_mut(){runtime.stop_verified_v1()?;}
    *managed=None;

    let activated=m.run_start_v190(maintenance,
        |cancel|activate(state,signed,&rec,cancel))?;
    m.renew_start_v190(maintenance)?;
    if let Some(r)=command{
        journal.append(r.with_stage(Stage::Verified))?;
        journal.append(r.with_stage(Stage::Certified))?;
        journal.append(r.activated(identity))?;
    }
    Ok(activated)
}

pub(super) fn require_active_approval(
    state:&NodeState,current:&str,
    record:Option<&crate::core::idle_provisioning_v1::Record>,
    refresh:bool,
)->Result<(),String>{
    use crate::core::{signed_model_registry as registry,
        idle_provisioning_v1::Stage};
    let mut signed=registry::active_or_cached_model_registry_v171()
        .ok_or("engine_active_registry_missing")?;
    let now=std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_|"engine_registry_clock_invalid")?.as_secs();
    if refresh||signed.payload.expires_at_unix<=now{
        let fresh=registry::fetch_signed_model_registry_v171()?;
        if fresh.payload.issued_at_unix<signed.payload.issued_at_unix{
            return Err("engine_active_registry_rollback".into());
        }
        let compatible=compatible_runtime_registry_v190(
            &signed,&fresh,&state.models);
        registry::install_verified_model_registry_v171(fresh.clone());
        if !compatible{return Err("engine_active_approval_changed".into());}
        signed=fresh;
    }
    let p=profile(&signed,current).ok_or("engine_active_profile_revoked")?;
    p.require_production_v190()?;
    let expected=identity(p,state)?;
    let r=record.ok_or("engine_active_record_missing")?;
    if r.stage!=Stage::Activated||r.target_model!=current
        ||r.target_identity!=expected
        ||r.activation_identity.as_deref()!=Some(expected.as_str()){
        return Err("engine_active_identity_changed".into());
    }
    Ok(())
}

// No blanket change to Windows job transport. A candidate is only an offer.
// Enrollment needs the matching signed Windows profile, an exact recommendation,
// and a response from the existing independent control signer. A stored signed
// command must never be bypassed by falling back to uncontrolled polling.
#[cfg(windows)]
pub(super) fn windows_control_scope(
    state:&NodeState,stop:&AtomicBool,hardware:&str,wallet:&str,key:&str,bearer:&str,
)->Result<Option<crate::core::controlled_execution_v1::WindowsControlScope>,String>{
    use crate::core::{controlled_execution_v1::{approved_control_signer,WindowsControlScope},
        model_provisioning::approved_engine_profile_v190,
        node_control_client_v1::{ControlClient,ControlStore},node_control_v1::LocalIntent,
        signed_model_registry::active_or_cached_model_registry_v171};
    let root=crate::adapters::app_data_dir().join("node-control-v1");
    let signer=approved_control_signer().ok_or("controlled_signer_not_approved")?;
    if root.try_exists().map_err(|_|"control_store_directory_failed")?
        && ControlStore::open(&root,hardware,signer)?.saved()?.is_some(){
        return WindowsControlScope::enter().map(Some);
    }
    if !controlled_local_running_v1(stop)
        ||crate::core::production_task_http::api_base()!="https://api.edgeswarm.io"
        ||env::var("EDGESWARM_LLAMA_BASE_URL").is_ok_and(|v|!v.trim().is_empty())
        ||crate::core::execution_model::primary_certified_model(state).is_none(){
        return Ok(None);
    }
    let Some(signed)=active_or_cached_model_registry_v171() else{return Ok(None)};
    let Some(p)=signed.payload.engine_profiles_v190.iter()
        .find(|p|p.for_this_host()&&p.require_production_v190().is_ok()) else{return Ok(None)};
    let mut payload=model_recommendation_payload_v1(state);
    if payload["windowsGizInferCandidateV190"]["modelId"]!=p.selected_model{return Ok(None);}
    payload["supportsSignedEngineProfilesV190"]=json!(true);
    let Ok(rec)=fetch_model_recommendation_v1("https://api.edgeswarm.io",&payload)
        else{return Ok(None)};
    if approved_engine_profile_v190(&rec,&signed).ok()!=Some(p)
        ||p.require_resources().is_err()||!controlled_local_running_v1(stop){return Ok(None);}
    let client=ControlClient::new_https("https://api.edgeswarm.io/","api.edgeswarm.io")?;
    let store=ControlStore::open(&root,hardware,signer)?;
    if client.poll(&store,wallet,key,bearer,LocalIntent::Running).is_err(){
        println!("WINDOWS_GIZ_CONTROL_UNCONFIRMED=true");
        if store.saved()?.is_none(){return Ok(None);}
    }
    WindowsControlScope::enter().map(Some)
}
