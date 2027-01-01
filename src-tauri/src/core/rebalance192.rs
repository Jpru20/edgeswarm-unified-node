// Part of node_service. All changes happen on the dispatcher thread after an
// empty poll. The old certificate and its artifact remain intact for rollback.
use super::*;
use crate::core::{model_provisioning as pack, signed_model_registry as registry};
use std::io::Write;
use std::path::{Path,PathBuf};
const PROTOCOL:&str="prepare-idle-v192";
pub(crate) fn enabled()->bool {
    automatic(|key|env::var_os(key))
}
fn automatic(get:impl Fn(&str)->Option<std::ffi::OsString>)->bool {
    cfg!(any(all(target_os="macos",target_arch="aarch64"),
        all(windows,target_arch="x86_64"),
        all(target_os="linux",any(target_arch="aarch64",target_arch="x86_64"))))
        && ["EDGESWARM_MODEL","EDGESWARM_PREFERRED_MODEL","EDGESWARM_MODEL_ID",
            "EDGESWARM_LLAMA_BASE_URL","EDGESWARM_RESIDENT_PROFILE",
            "EDGESWARM_DISABLE_ADAPTIVE_SIGNUP"].iter().all(|n|get(n).is_none())
        && get("EDGESWARM_LINUX_MODEL_ROLE").is_none_or(|v|v=="auto")
}
fn root()->PathBuf {crate::adapters::app_data_dir().join("idle-assignment-v192")}
fn record_dir(dir:&Path)->Result<(),String>{
    std::fs::create_dir_all(dir).map_err(|_|"move_directory")?;
    if !std::fs::symlink_metadata(dir).is_ok_and(|m|m.is_dir()){return Err("move_directory_type".into())}
    Ok(())
}
fn last(dir:&Path)->Result<Option<(u64,Value)>,String>{
    let mut newest=None;
    let items=match std::fs::read_dir(dir){
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        x=>x.map_err(|_|"move_directory_read")?
    };
    for e in items {
        let path=e.map_err(|_|"move_entry")?.path();
        if path.extension().and_then(|v|v.to_str())!=Some("json"){continue}
        let n=path.file_stem().and_then(|v|v.to_str()).and_then(|v|v.parse::<u64>().ok())
            .ok_or("move_record_name")?;
        if newest.as_ref().is_none_or(|(old,_):&(u64,PathBuf)|n>*old){newest=Some((n,path))}
    }
    let Some((n,path))=newest else{return Ok(None)};
    let meta=std::fs::symlink_metadata(&path).map_err(|_|"move_stat")?;
    if !meta.is_file()||meta.len()>2048{return Err("move_invalid_record".into())}
    let bytes=std::fs::read(path).map_err(|_|"move_read")?;
    Ok(Some((n,serde_json::from_slice(&bytes).map_err(|_|"move_decode")?)))
}
// Immutable generations avoid non-atomic remove/replace on Windows. The node's
// existing process lock serializes writers. An interrupted write is ignored.
fn write(dir:&Path,hardware:&str,prior:&str,target:&str,done:bool)->Result<(),String>{
    record_dir(dir)?;
    let n=last(dir)?.map_or(0,|x|x.0).checked_add(1).ok_or("move_sequence")?;
    let tmp=dir.join(format!("{}.tmp",uuid::Uuid::new_v4()));
    let mut file=std::fs::OpenOptions::new().create_new(true).write(true).open(&tmp)
        .map_err(|_|"move_create")?;
    let doc=json!({"version":PROTOCOL,"hardware":hardware,"prior":prior,"target":target,"done":done});
    file.write_all(doc.to_string().as_bytes()).and_then(|_|file.sync_all()).map_err(|_|"move_sync")?;
    drop(file);
    std::fs::rename(tmp,dir.join(format!("{n}.json"))).map_err(|_|"move_commit")?;
    #[cfg(unix)]
    std::fs::File::open(dir).and_then(|d|d.sync_all()).map_err(|_|"move_dir_sync")?;
    Ok(())
}
fn recover(dir:&Path,hardware:&str)->Result<Option<String>,String>{
    let Some((_,doc))=last(dir)? else{return Ok(None)};
    if doc["version"]!=PROTOCOL||doc["hardware"]!=hardware{return Err("move_hardware".into())}
    let done=doc["done"].as_bool().ok_or("move_stage")?;
    let id=doc[if done{"target"}else{"prior"}].as_str().ok_or("move_model")?;
    if id.is_empty()||id.len()>128{return Err("move_model_id".into())}
    Ok(Some(id.into()))
}
pub(super) fn startup(hardware:&str)->Result<Option<String>,String>{
    if enabled(){recover(&root(),hardware)}else{Ok(None)}
}
fn one(h:&mut ProductionHeartbeatV1,selected:&str){
    if let Some(cap)=h.model_capability.clone(){
        h.capabilities.retain(|v|!v.starts_with("Neural-Inference")||*v==cap);
        h.eligible_model_capabilities=vec![cap];
        h.models_available=vec![selected.to_owned()];
        h.metadata.model_capacity_v1.retain(|m|m.selected_model==selected);
    }
}
pub(super) fn restore_start(state:&NodeState,h:&mut ProductionHeartbeatV1,id:&str)->Result<(),String>{
    verified_idle_runtime_config_v177(state,id)?;
    apply_active_model_heartbeat_v1(h,state,id)?;
    one(h,id); Ok(())
}
pub(super) fn request(auth:&crate::core::production_task_http::LocalAuth,
    state:&NodeState,worker:&str,prior:&str,idle:u64)->Result<Option<Value>,String>{
    if !enabled()||idle<900{return Ok(None)}
    let base=crate::core::production_task_http::api_base();
    if base!="https://api.edgeswarm.io"{return Ok(None)}
    let mut device=model_recommendation_payload_v1(state);
    let storage=device.as_object_mut().and_then(|b|b.remove("storage192")).ok_or("storage192_missing")?;
    if device["supportsSignedEngineProfilesV190"]==true||storage["ok"]!=true{return Ok(None)}
    #[cfg(target_os="linux")]
    if device["cudaAvailable"]==true{
        if device["supportsLinuxCudaTier5V1"]!=true{
            registry::linux_cuda_v1::describe(&mut device,true);
        }
        if device["supportsLinuxCudaTier5V1"]==true{device["linuxModelRoleV1"]=json!("auto");}
    }
    let client=Client::builder().timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none()).build().map_err(|_|"move_http")?;
    let reply:Value=client.post(format!("{base}/node/model-migration/prepare-v192"))
        .bearer_auth(&auth.access_token)
        .json(&json!({"device":device,"storage":storage,"version":PROTOCOL,"idleSeconds":idle,"worker":worker,"fromModel":prior}))
        .send().and_then(|r|r.error_for_status()).and_then(|r|r.json()).map_err(|_|"move_offer")?;
    if reply["ok"]==false{return Ok(None)}
    if reply["ok"]!=true||reply["version"]!=PROTOCOL||reply["assignmentWithdrawn"]!=true||
        reply["hardwareId"].as_str()!=Some(state.hardware_identity.hardware_id.as_str())||
        reply["fromModel"]!=prior||reply["toModel"]==prior||
        reply["toModel"].as_str().is_none()||reply["toModel"]!=reply["recommendedModel"]["id"]{
        return Err("move_permit".into());
    }
    Ok(Some(reply))
}
fn live(state:NodeState,id:&str,stop:&AtomicBool)->Result<ControlledRefreshActivationV1,String>{
    let (config,acceleration)=verified_idle_runtime_config_v177(&state,id)?;
    let slots=certified_concurrency_for_model_v1(&state,id);
    if slots==0||!controlled_local_running_v1(stop){return Err("move_inactive".into())}
    let (runtime,local)=start_certified_controlled_runtime_v1(&state,id,&config,&acceleration,slots,
        ||if controlled_local_running_v1(stop){Ok(())}else{Err("move_cancelled".into())})?;
    let mut heartbeat=ProductionHeartbeatV1::from_node_state(&state,env!("CARGO_PKG_VERSION"),"laptop",&[]);
    let limit=apply_active_model_heartbeat_v1(&mut heartbeat,&state,id)?;
    heartbeat.runtime_acceleration=acceleration.clone();
    if limit!=slots{return Err("move_slots".into())}
    one(&mut heartbeat,id);
    Ok(ControlledRefreshActivationV1{state,selected:id.to_owned(),acceleration,limit,heartbeat,runtime,local})
}
// Re-measure after unloading the old weights. Never add VRAM to host RAM.
fn ram_needed(id:&str,metal:bool,linux_cuda:bool)->u64 {
    match id {
        "qwen2.5:3b"=>4,
        "qwen2.5:7b"=>8,
        "llama3.1:8b"=>9,
        "qwen2.5:14b"|"qwen2.5-coder:14b"|"gpt-oss:20b"=>14,
        "mistral-small:24b" if metal=>24,
        "gemma3:27b" if metal=>26,
        "qwen3.6:35b-a3b" if metal=>32,
        "qwen3.6:35b-a3b" if !linux_cuda=>12,
        _=>10,
    }
}
fn prepare(state:&NodeState,prior:&str,reply:&Value,stop:&Arc<AtomicBool>)
    ->Result<ControlledRefreshActivationV1,String>{
    let ram=state.hardware.total_memory_bytes;
    let old=registry::active_or_cached_model_registry_v171().ok_or("move_registry_missing")?;
    let signed=registry::fetch_signed_model_registry_v171()?;
    let rec=pack::parse_model_recommendation_v1(reply)?;
    let id=rec.model_id.clone();
    let target=signed.payload.models.iter().find(|m|m.selected_model==id).ok_or("move_unregistered")?;
    let source=signed.payload.models.iter().find(|m|m.selected_model==prior).ok_or("move_source")?;
    check_refresh_registry_v1(&old,&signed,state,target)?;
    if !pack::idle_text_definition_allowed_v1(source,&signed,ram)||!rec.should_download||rec.download_blocked||
       rec.runtime!="llama.cpp"||rec.files.len()!=1||rec.files[0].model_id.as_deref()!=Some(id.as_str())||
       source.tier.abs_diff(target.tier)>1||source.artifacts[0].filename==target.artifacts[0].filename||
       rec.files[0].sha256!=target.artifacts[0].sha256||!controlled_local_running_v1(stop){
        return Err("move_ineligible".into())
    }
    let mut system=sysinfo::System::new();
    system.refresh_memory();
    let need=ram_needed(&id,cfg!(target_os="macos"),cfg!(target_os="linux")&&target.min_ram_gb==30);
    if system.available_memory()>>30 < need{return Err("move_memory_pressure".into())}
    let expected=pack::model_root_v1().join(&target.artifacts[0].filename);
    registry::install_verified_model_registry_v171(signed.clone());
    let staged=pack::stage_idle_model_pack_v1(rec,&signed,ram,stop.clone())?;
    let fresh=registry::fetch_signed_model_registry_v171()?;
    check_refresh_registry_v1(&signed,&fresh,state,target)?;
    registry::install_verified_model_registry_v171(fresh.clone());
    let installed=pack::publish_idle_model_pack_v1(&staged,&fresh,ram,stop.clone())?;
    if installed.len()!=1||std::fs::canonicalize(&installed[0]).ok()!=
        Some(std::fs::canonicalize(&expected).map_err(|_|"move_model_path")?)||
        crate::core::certificate_match::sha256_file(&expected)?!=target.artifacts[0].sha256||
        !controlled_local_running_v1(stop){return Err("move_artifact".into())}
    let config=LlamaProcessConfig::for_model(expected.clone())?;
    let exe=config.executable.to_str().ok_or("move_runtime")?.to_owned();
    crate::core::real_capacity_certification::certify_model_path_guarded_v1(
        expected.to_str().ok_or("move_path")?.to_owned(),exe,Some(stop.clone()))?;
    let final_reg=registry::fetch_signed_model_registry_v171()?;
    check_refresh_registry_v1(&fresh,&final_reg,state,target)?;
    registry::install_verified_model_registry_v171(final_reg);
    let next=NodeState::detect();
    let (actual,_)=verified_idle_runtime_config_v177(&next,&id)?;
    if actual.executable!=config.executable||
       std::fs::canonicalize(&actual.model_path).ok()!=Some(std::fs::canonicalize(expected)
        .map_err(|_|"move_identity")?){return Err("move_runtime_changed".into())}
    live(next,&id,stop)
}
pub(super) fn switch(state:&NodeState,prior:&str,reply:&Value,stop:&Arc<AtomicBool>,
    managed:&mut Option<ManagedRuntimeV1>,local:&mut Option<ProductionLlamaClient>)
    ->Result<ControlledRefreshActivationV1,String>{
    let id=reply["toModel"].as_str().ok_or("move_target")?;
    let hw=&state.hardware_identity.hardware_id;
    let path=root();
    verified_idle_runtime_config_v177(state,prior)?;
    write(&path,hw,prior,id,false)?;
    *local=None;
    managed.as_mut().ok_or("move_runtime_missing")?.stop_verified_v1()?;
    *managed=None;
    settle(&path,hw,prior,id,prepare(state,prior,reply,stop),||controlled_local_running_v1(stop),||{
        live(NodeState::detect(),prior,stop)
    })
}
fn settle<T>(path:&Path,hw:&str,prior:&str,id:&str,attempt:Result<T,String>,
    running:impl FnOnce()->bool,restore:impl FnOnce()->Result<T,String>)->Result<T,String>{
    let attempt=attempt.and_then(|active|{
        write(&path,hw,prior,id,true)?;
        Ok(active)
    });
    match attempt{
        Ok(next)=>Ok(next),
        Err(_) if !running()=>Err("move_cancelled".into()),
        Err(_)=>{
            println!("MODEL_SWITCH_192=ROLLBACK");
            // The durable intent already selects prior. A directory sync
            // failure after rename must not leave the target committed.
            if recover(path,hw)?.as_deref()!=Some(prior){write(path,hw,prior,id,false)?;}
            restore()
        }
    }
}
#[cfg(test)]
mod assignment192_tests{
    use super::*;
    #[test]fn automatic_without_configuration(){
        assert!(automatic(|_|None));
        let role="EDGESWARM_LINUX_MODEL_ROLE";
        for value in ["auto","general","code","invalid"]{
            assert_eq!(automatic(|k|(k==role).then(||value.into())),value=="auto");
        }
        for fixed in ["EDGESWARM_MODEL_ID","EDGESWARM_LLAMA_BASE_URL","EDGESWARM_RESIDENT_PROFILE"]{
            assert!(!automatic(|k|(k==fixed).then(||"fixed".into())));
        }
    }
    #[test]fn unified_memory_and_cuda_are_distinct(){
        let q="qwen3.6:35b-a3b";
        assert_eq!((ram_needed(q,true,false),ram_needed(q,false,false),ram_needed(q,false,true)),(32,12,10));
        assert_eq!(ram_needed("gemma3:27b",true,false),26);
    }
    #[test]fn restart_after_interruption(){
        let path=std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert_eq!(recover(&path,"a").unwrap(),None);
        write(&path,"a","old","new",false).unwrap();
        std::fs::write(path.join("interrupted.tmp"),b"{").unwrap();
        assert_eq!(recover(&path,"a").unwrap().as_deref(),Some("old"));
        assert!(recover(&path,"another").is_err());
        write(&path,"a","old","new",true).unwrap();
        assert_eq!(recover(&path,"a").unwrap().as_deref(),Some("new"));
        write(&path,"a","new","old",false).unwrap();
        assert_eq!(recover(&path,"a").unwrap().as_deref(),Some("new"));
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]fn activation_failure_restores_prior_or_stays_offline(){
        let p=std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        for cause in ["download","hash","certification","runtime_health"]{
            write(&p,"a","old","new",false).unwrap();
            let r=settle(&p,"a","old","new",Err(cause.into()),||true,||Ok("old"));
            assert_eq!(r.unwrap(),"old");
            assert_eq!(recover(&p,"a").unwrap().as_deref(),Some("old"));
        }
        let fail=||Err::<(),String>("offline".into());
        assert_eq!(settle(&p,"a","old","new",fail(),||true,fail),fail());
        assert!(settle(&p,"a","old","new",fail(),||false,||panic!()).is_err());
        assert_eq!(settle(&p,"a","old","new",Ok("new"),||true,||panic!()).unwrap(),"new");
        assert_eq!(recover(&p,"a").unwrap().as_deref(),Some("new"));
        std::fs::remove_dir_all(p).unwrap();
    }
    #[test]fn corrupt_record_never_selects_target(){
        let path=std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        record_dir(&path).unwrap();
        std::fs::write(path.join("1.json"),b"{}").unwrap();
        assert!(recover(&path,"a").is_err());
        std::fs::remove_dir_all(path).unwrap();
    }
}
